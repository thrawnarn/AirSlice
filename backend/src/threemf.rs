//! Reading Bambu/Orca 3MF projects: plates, thumbnails, settings, and the
//! slice results written by the slicer.

use crate::models::{FilamentInfo, Inspection, PlateInfo, PlateObject, SlicedFilament, Turn};
use anyhow::{Context, anyhow};
use quick_xml::events::{BytesStart, Event};
use std::{
    collections::HashMap,
    io::Read,
    path::{Path, PathBuf},
};

// ------------------------------------------------------------------ tiny DOM

#[derive(Debug, Default, Clone)]
pub struct Node {
    pub name: String,
    pub attrs: HashMap<String, String>,
    pub children: Vec<Node>,
}

impl Node {
    fn attr(&self, k: &str) -> Option<&str> {
        self.attrs.get(k).map(String::as_str)
    }
    fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> + 'a {
        self.children.iter().filter(move |c| c.name == name)
    }
    /// `<metadata key="k" value="v"/>` children as a map.
    fn metadata(&self) -> HashMap<String, String> {
        self.children_named("metadata")
            .filter_map(|m| Some((m.attr("key")?.to_string(), m.attr("value").unwrap_or("").to_string())))
            .collect()
    }
}

fn element(e: &BytesStart<'_>) -> anyhow::Result<Node> {
    let mut node = Node { name: e.local_name().as_ref().to_string(), ..Default::default() };
    for a in e.attributes().flatten() {
        let key = a.key.local_name().as_ref().to_string();
        let value = unescape(&a.value);
        node.attrs.insert(key, value);
    }
    Ok(node)
}

fn unescape(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_string();
    }
    raw.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

fn entry_names(zip: &zip::ZipArchive<std::fs::File>) -> Vec<String> {
    zip.file_names().filter_map(|n| n.ok().map(|c| c.into_owned())).collect()
}

pub fn parse_xml(text: &str) -> anyhow::Result<Node> {
    let mut reader = quick_xml::Reader::from_str(text);
    let mut stack: Vec<Node> = vec![Node { name: "#root".into(), ..Default::default() }];
    loop {
        match reader.read_event().context("invalid XML")? {
            Event::Start(e) => stack.push(element(&e)?),
            Event::Empty(e) => {
                let n = element(&e)?;
                stack.last_mut().unwrap().children.push(n);
            }
            Event::End(_) => {
                if stack.len() > 1 {
                    let n = stack.pop().unwrap();
                    stack.last_mut().unwrap().children.push(n);
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    while stack.len() > 1 {
        let n = stack.pop().unwrap();
        stack.last_mut().unwrap().children.push(n);
    }
    Ok(stack.pop().unwrap())
}

// ------------------------------------------------------------------ archive

fn open(path: &Path) -> anyhow::Result<zip::ZipArchive<std::fs::File>> {
    let f = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    zip::ZipArchive::new(f).context("not a valid 3MF (zip) file")
}

fn read_entry(zip: &mut zip::ZipArchive<std::fs::File>, name: &str, limit: u64) -> Option<Vec<u8>> {
    let entry = zip.by_name(name).ok()?;
    let mut buf = Vec::new();
    entry.take(limit).read_to_end(&mut buf).ok()?;
    Some(buf)
}

fn read_text(zip: &mut zip::ZipArchive<std::fs::File>, name: &str) -> Option<String> {
    read_entry(zip, name, 64 * 1024 * 1024).map(|b| String::from_utf8_lossy(&b).into_owned())
}

fn plate_gcode_index(name: &str) -> Option<u32> {
    name.strip_prefix("Metadata/plate_")?.strip_suffix(".gcode")?.parse().ok()
}

/// Normalize "FF0000", "#ff0000ff" -> "#FF0000".
pub fn hex_color(raw: &str) -> String {
    let hex: String = raw.trim().trim_start_matches('#').chars().take(6).collect();
    if hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()) { format!("#{}", hex.to_uppercase()) } else { String::new() }
}

fn json_list(v: &serde_json::Value, key: &str) -> Vec<String> {
    match v.get(key) {
        Some(serde_json::Value::Array(a)) => a.iter().map(|x| x.as_str().unwrap_or("").to_string()).collect(),
        Some(serde_json::Value::String(s)) => s.split(';').map(str::to_string).collect(),
        _ => vec![],
    }
}

/// Inspect a downloaded file. Meshes (STL/OBJ/STEP) are a single "plate".
pub fn inspect(path: &Path) -> anyhow::Result<Inspection> {
    let lower = path.to_string_lossy().to_lowercase();
    if !lower.ends_with(".3mf") {
        return Ok(Inspection {
            kind: "mesh".into(),
            plates: vec![PlateInfo { index: 1, name: None, has_thumbnail: false, object_count: 1, objects: vec![], prediction_secs: None, weight_g: None, filaments: None }],
            ..Default::default()
        });
    }
    let mut zip = open(path)?;
    let names: Vec<String> = entry_names(&zip);
    let sliced_plates: Vec<u32> = names.iter().filter_map(|n| plate_gcode_index(n)).collect();

    let mut plates: Vec<PlateInfo> = Vec::new();
    if let Some(xml) = read_text(&mut zip, "Metadata/model_settings.config")
        && let Ok(root) = parse_xml(&xml) {
            for config in root.children_named("config") {
                for plate in config.children_named("plate") {
                    let meta = plate.metadata();
                    let Some(index) = meta.get("plater_id").and_then(|v| v.parse::<u32>().ok()) else { continue };
                    let names: HashMap<String, String> = config
                        .children_named("object")
                        .filter_map(|o| Some((o.attr("id")?.to_string(), o.metadata().get("name")?.clone())))
                        .collect();
                    let objects: Vec<PlateObject> = plate
                        .children_named("model_instance")
                        .filter_map(|i| i.metadata().get("object_id").cloned())
                        .map(|id| PlateObject { name: names.get(&id).cloned().unwrap_or_else(|| format!("Object {id}")), id })
                        .collect();
                    plates.push(PlateInfo {
                        index,
                        name: meta.get("plater_name").filter(|n| !n.trim().is_empty()).cloned(),
                        has_thumbnail: false,
                        object_count: objects.len() as u32,
                        objects,
                        prediction_secs: None,
                        weight_g: None,
                        filaments: None,
                    });
                }
            }
        }
    if plates.is_empty() {
        // Plain 3MF from other tools, or a sliced file: derive from contents.
        let mut idx: Vec<u32> = if sliced_plates.is_empty() { vec![1] } else { sliced_plates.clone() };
        idx.sort_unstable();
        idx.dedup();
        plates = idx.into_iter().map(|i| PlateInfo { index: i, name: None, has_thumbnail: false, object_count: 0, objects: vec![], prediction_secs: None, weight_g: None, filaments: None }).collect();
        // A plain 3MF: every build item is an object on its one plate.
        if sliced_plates.is_empty()
            && let Some(model) = read_text(&mut zip, "3D/3dmodel.model")
            && let [plate] = plates.as_mut_slice()
        {
            plate.objects = plain_objects(&model);
            plate.object_count = plate.objects.len() as u32;
        }
    }
    // A sliced file can only print the plates that have G-code.
    if !sliced_plates.is_empty() {
        plates.retain(|p| sliced_plates.contains(&p.index));
    }
    // Plates without objects can't be printed.
    if plates.iter().any(|p| p.object_count > 0) {
        plates.retain(|p| p.object_count > 0 || sliced_plates.contains(&p.index));
    }
    for p in &mut plates {
        p.has_thumbnail = thumbnail_entry(&names, p.index).is_some();
    }
    // Estimates the file brings along (projects saved after slicing, and
    // every pre-sliced file).
    if let Some(xml) = read_text(&mut zip, "Metadata/slice_info.config")
        && let Ok(root) = parse_xml(&xml)
    {
        for plate in root.children_named("config").flat_map(|c| c.children_named("plate")) {
            let meta = plate.metadata();
            let Some(index) = meta.get("index").and_then(|v| v.parse::<u32>().ok()) else { continue };
            if let Some(p) = plates.iter_mut().find(|p| p.index == index) {
                p.prediction_secs = meta.get("prediction").and_then(|v| v.parse::<f64>().ok()).filter(|v| *v > 0.0).map(|v| v as u64);
                p.weight_g = meta.get("weight").and_then(|v| v.parse::<f64>().ok()).filter(|v| *v > 0.0);
            }
        }
    }
    plates.sort_by_key(|p| p.index);

    let mut out = Inspection {
        kind: if sliced_plates.is_empty() { "project".into() } else { "sliced".into() },
        plates,
        ..Default::default()
    };
    if let Some(text) = read_text(&mut zip, "Metadata/project_settings.config")
        && let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
            out.printer_model = v.get("printer_model").and_then(|s| s.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
            out.printer_profile =
                v.get("printer_settings_id").and_then(|s| s.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
            let types = json_list(&v, "filament_type");
            let colors = json_list(&v, "filament_colour");
            out.filaments = types
                .iter()
                .enumerate()
                .map(|(i, t)| FilamentInfo { kind: t.clone(), color: colors.get(i).map(|c| hex_color(c)).unwrap_or_default() })
                .collect();
            set_plate_filaments(&mut zip, &names, &mut out, &v);
        }
    // A plain 3MF whose part colours became slots (`prepare_plain`).
    if out.filaments.is_empty()
        && out.kind == "project"
        && let Some(colours) = read_text(&mut zip, PLAIN_COLOURS).and_then(|t| serde_json::from_str::<Vec<String>>(&t).ok())
    {
        out.filaments = colours.into_iter().map(|color| FilamentInfo { kind: "PLA".into(), color }).collect();
    }
    Ok(out)
}

/// Settings that send a feature to a filament of its own, 0 meaning the object's.
const FEATURE_FILAMENTS: &[&str] = &["support_filament", "support_interface_filament", "wall_filament", "sparse_infill_filament", "solid_infill_filament"];

/// Work out each plate's filament slots from the objects on it. Left unknown
/// when something else can bring in a filament: painting, or a change per layer.
fn set_plate_filaments(zip: &mut zip::ZipArchive<std::fs::File>, names: &[String], out: &mut Inspection, project: &serde_json::Value) {
    let count = out.filaments.len() as u32;
    if count == 0 {
        return;
    }
    if read_text(zip, CUSTOM_GCODE).is_some_and(|t| regex::Regex::new(r#"\bextruder="[1-9]"#).is_ok_and(|r| r.is_match(&t))) {
        return;
    }
    if names.iter().filter(|n| n.ends_with(".model")).any(|n| has_painting(zip, n)) {
        return;
    }
    let Some(root) = read_text(zip, MODEL_SETTINGS).and_then(|x| parse_xml(&x).ok()) else { return };
    let number = |m: &HashMap<String, String>, key: &str| m.get(key).and_then(|v| v.parse::<u32>().ok()).filter(|n| *n > 0);
    let mut by_object: HashMap<String, Vec<u32>> = HashMap::new();
    for object in root.children_named("config").flat_map(|c| c.children_named("object")) {
        let Some(id) = object.attr("id") else { continue };
        let meta = object.metadata();
        let own = number(&meta, "extruder");
        let mut slots = Vec::new();
        let mut parts = 0;
        for part in object.children_named("part") {
            parts += 1;
            let m = part.metadata();
            slots.extend(number(&m, "extruder").or(own));
            slots.extend(FEATURE_FILAMENTS.iter().filter_map(|k| number(&m, k)));
        }
        if parts == 0 {
            slots.extend(own);
        }
        slots.extend(FEATURE_FILAMENTS.iter().filter_map(|k| number(&meta, k)));
        by_object.insert(id.to_string(), slots);
    }
    let global: Vec<u32> = FEATURE_FILAMENTS.iter().flat_map(|k| json_list(project, k)).filter_map(|v| v.parse().ok()).filter(|n| *n > 0).collect();
    for plate in &mut out.plates {
        let mut slots: Vec<u32> = plate.objects.iter().filter_map(|o| by_object.get(&o.id)).flatten().chain(&global).copied().collect();
        // An object without a filament of its own takes the first.
        if plate.objects.iter().any(|o| by_object.get(&o.id).is_none_or(Vec::is_empty)) {
            slots.push(1);
        }
        slots.sort_unstable();
        slots.dedup();
        if !plate.objects.is_empty() && !slots.is_empty() && slots.iter().all(|s| *s <= count) {
            plate.filaments = Some(slots);
        }
    }
}

/// Whether a model file holds painted triangles, read in pieces since these files can be huge.
fn has_painting(zip: &mut zip::ZipArchive<std::fs::File>, name: &str) -> bool {
    const MARKS: [&[u8]; 2] = [b"paint_color=", b"mmu_segmentation="];
    let Ok(mut file) = zip.by_name(name) else { return true };
    let mut buf = vec![0u8; 1 << 20];
    let mut kept = 0;
    loop {
        let Ok(read) = file.read(&mut buf[kept..]) else { return true };
        if read == 0 {
            return false;
        }
        let end = kept + read;
        if MARKS.iter().any(|m| buf[..end].windows(m.len()).any(|w| w == *m)) {
            return true;
        }
        // Keep the tail, in case a mark falls between two pieces.
        kept = 32.min(end);
        buf.copy_within(end - kept..end, 0);
    }
}

fn thumbnail_entry(names: &[String], plate: u32) -> Option<String> {
    [
        format!("Metadata/plate_{plate}.png"),
        format!("Metadata/top_{plate}.png"),
        format!("Metadata/plate_{plate}_small.png"),
        format!("Metadata/pick_{plate}.png"),
    ]
    .into_iter()
    .find(|c| names.contains(c))
    .or_else(|| (plate == 1).then(|| "Metadata/thumbnail.png".to_string()).filter(|c| names.contains(c)))
}

pub fn thumbnail(path: &Path, plate: u32) -> anyhow::Result<Vec<u8>> {
    let mut zip = open(path)?;
    let names: Vec<String> = entry_names(&zip);
    let entry = thumbnail_entry(&names, plate).ok_or_else(|| anyhow!("no thumbnail for plate {plate}"))?;
    read_entry(&mut zip, &entry, 16 * 1024 * 1024).ok_or_else(|| anyhow!("could not read thumbnail"))
}

#[derive(Debug, Clone, Default)]
pub struct PlateSlice {
    pub index: u32,
    pub gcode_entry: Option<String>,
    pub prediction_secs: Option<u64>,
    pub weight_g: Option<f64>,
    pub filaments: Vec<SlicedFilament>,
    /// Objects on the plate (every copy counts).
    pub object_count: u32,
}

/// Read the slicer's per-plate results from a sliced 3MF.
pub fn slice_results(path: &Path) -> anyhow::Result<(Vec<PlateSlice>, u32)> {
    let mut zip = open(path)?;
    let names: Vec<String> = entry_names(&zip);
    let gcode_entries: Vec<(u32, String)> = names.iter().filter_map(|n| Some((plate_gcode_index(n)?, n.clone()))).collect();
    let mut plates: Vec<PlateSlice> = Vec::new();

    if let Some(xml) = read_text(&mut zip, "Metadata/slice_info.config") {
        let root = parse_xml(&xml)?;
        for config in root.children_named("config") {
            for plate in config.children_named("plate") {
                let meta = plate.metadata();
                let Some(index) = meta.get("index").and_then(|v| v.parse().ok()) else { continue };
                let filaments = plate
                    .children_named("filament")
                    .filter_map(|f| {
                        Some(SlicedFilament {
                            id: f.attr("id")?.parse().ok()?,
                            kind: f.attr("type").unwrap_or("").to_string(),
                            color: hex_color(f.attr("color").unwrap_or("")),
                            used_g: f.attr("used_g").and_then(|v| v.parse().ok()).unwrap_or(0.0),
                            used_m: f.attr("used_m").and_then(|v| v.parse().ok()).unwrap_or(0.0),
                        })
                    })
                    .collect();
                plates.push(PlateSlice {
                    index,
                    gcode_entry: gcode_entries.iter().find(|(i, _)| *i == index).map(|(_, n)| n.clone()),
                    prediction_secs: meta.get("prediction").and_then(|v| v.parse::<f64>().ok()).map(|v| v as u64),
                    weight_g: meta.get("weight").and_then(|v| v.parse().ok()),
                    filaments,
                    object_count: plate.children_named("object").count() as u32,
                });
            }
        }
    }
    // Fallback when slice_info is missing: G-code entries only.
    for (i, name) in &gcode_entries {
        if !plates.iter().any(|p| p.index == *i) {
            plates.push(PlateSlice { index: *i, gcode_entry: Some(name.clone()), ..Default::default() });
        }
    }
    plates.sort_by_key(|p| p.index);

    // Number of filament slots in the project = length of the AMS mapping.
    let mut slots = 0u32;
    if let Some(text) = read_text(&mut zip, "Metadata/project_settings.config")
        && let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
            slots = json_list(&v, "filament_type").len() as u32;
        }
    let max_used = plates.iter().flat_map(|p| p.filaments.iter().map(|f| f.id)).max().unwrap_or(1);
    Ok((plates, slots.max(max_used)))
}

/// The printer a 3MF is set up or sliced for.
pub fn printer_model(path: &Path) -> Option<String> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(path).ok()?).ok()?;
    let settings: serde_json::Value = serde_json::from_str(&read_text(&mut zip, "Metadata/project_settings.config")?).ok()?;
    settings.get("printer_model")?.as_str().filter(|m| !m.is_empty()).map(str::to_string)
}

/// Whether the 3MF carries slicer project settings (Bambu Studio/OrcaSlicer
/// projects do; plain 3MFs from CAD programs don't).
pub fn has_project_settings(path: &Path) -> bool {
    open(path).is_ok_and(|z| z.index_for_name(PROJECT_SETTINGS).is_some())
}

/// One project setting, e.g. `curr_bed_type`.
pub fn project_setting(path: &Path, key: &str) -> Option<String> {
    let mut zip = open(path).ok()?;
    let v: serde_json::Value = serde_json::from_str(&read_text(&mut zip, "Metadata/project_settings.config")?).ok()?;
    json_list(&v, key).into_iter().next().filter(|s| !s.is_empty())
}

/// The process settings the project's author changed from the system preset
/// (the first entry of `different_settings_to_system`), with the project's
/// values, plus the preset they were made from (`print_settings_id`).
pub fn changed_process_settings(path: &Path) -> (Vec<(String, serde_json::Value)>, Option<String>) {
    let Ok(mut zip) = open(path) else { return (vec![], None) };
    let Some(v) = read_text(&mut zip, PROJECT_SETTINGS).and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()) else {
        return (vec![], None);
    };
    (changed_process_from(&v), json_list(&v, "print_settings_id").into_iter().next().filter(|s| !s.is_empty()))
}

fn changed_process_from(v: &serde_json::Value) -> Vec<(String, serde_json::Value)> {
    let process = json_list(v, "different_settings_to_system").into_iter().next().unwrap_or_default();
    process
        .split(';')
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .filter_map(|k| v.get(k).map(|val| (k.to_string(), val.clone())))
        .collect()
}

/// Copies the project at `src` to `dest` with project settings changed:
/// `drop` keys are removed (also from per-object overrides) so the slicer
/// falls back to its own defaults, `set` keys get a new value. Every other
/// entry is copied unchanged.
pub fn edit_settings(src: &Path, dest: &Path, drop: &[String], set: &[(String, String)]) -> anyhow::Result<()> {
    rewrite(src, dest, &[PROJECT_SETTINGS, MODEL_SETTINGS], |name, text| {
        Ok(if name == PROJECT_SETTINGS {
            let mut v: serde_json::Value = serde_json::from_str(&text).context("reading project settings")?;
            if let Some(map) = v.as_object_mut() {
                for k in drop {
                    map.remove(k);
                }
                for (k, value) in set {
                    map.insert(k.clone(), serde_json::Value::String(value.clone()));
                }
            }
            serde_json::to_vec_pretty(&v)?
        } else {
            // One `<metadata key=".." value=".."/>` per line.
            let kept: Vec<&str> = text
                .lines()
                .filter(|l| !drop.iter().any(|k| l.trim_start().starts_with(&format!("<metadata key=\"{k}\""))))
                .collect();
            kept.join("\n").into_bytes()
        })
    })
}

/// Copies the project with only the `keep` objects (ids) left on `plate`.
/// The others stay in the file but no longer belong to the plate, which is
/// how OrcaSlicer leaves them out (removing their build item breaks loading).
pub fn keep_plate_objects(src: &Path, dest: &Path, plate: u32, keep: &[String]) -> anyhow::Result<()> {
    if !is_plain(src) {
        return keep_project_objects(src, dest, plate, keep);
    }
    // A plain 3MF has no plates: its build items are the objects.
    let item = regex::Regex::new(r#"(?s)\s*<item\b[^>]*?(?:/>|>.*?</item>)"#)?;
    let object_id = regex::Regex::new(r#"\bobjectid="([^"]*)""#)?;
    rewrite(src, dest, &["3D/3dmodel.model"], |_, text| {
        let edited = item.replace_all(&text, |m: &regex::Captures| {
            let id = object_id.captures(&m[0]).map(|c| c[1].to_string()).unwrap_or_default();
            if keep.contains(&id) { m[0].to_string() } else { String::new() }
        });
        Ok(edited.into_owned().into_bytes())
    })
}

fn keep_project_objects(src: &Path, dest: &Path, plate: u32, keep: &[String]) -> anyhow::Result<()> {
    let instance = regex::Regex::new(r#"(?s)\s*<model_instance>.*?</model_instance>"#)?;
    let object_id = regex::Regex::new(r#"key="object_id" value="([^"]*)""#)?;
    let plate_block = regex::Regex::new(r#"(?s)<plate>.*?</plate>"#)?;
    let plate_id = format!(r#"key="plater_id" value="{plate}""#);
    rewrite(src, dest, &[MODEL_SETTINGS], |_, text| {
        let edited = plate_block.replace_all(&text, |p: &regex::Captures| {
            let block = &p[0];
            if !block.contains(&plate_id) {
                return block.to_string();
            }
            instance
                .replace_all(block, |m: &regex::Captures| {
                    let id = object_id.captures(&m[0]).map(|c| c[1].to_string()).unwrap_or_default();
                    if keep.contains(&id) { m[0].to_string() } else { String::new() }
                })
                .into_owned()
        });
        Ok(edited.into_owned().into_bytes())
    })
}

/// Copies the project with the build items of `turns` turned: tipped over
/// around X, then Y, then turned around Z (degrees, counter-clockwise looking
/// down each axis). Each item keeps the middle of its footprint where it was
/// and its lowest point at the same height, so a tipped object lies on the
/// plate again. Without points (no mesh found) it turns about its origin.
pub fn rotate_objects(src: &Path, dest: &Path, turns: &[(String, Turn)]) -> anyhow::Result<()> {
    turn_items(src, dest, turns, None, None)
}

/// `rotate_objects`, optionally starting each item from `scale` × identity
/// instead of its own orientation.
fn turn_items(src: &Path, dest: &Path, turns: &[(String, Turn)], scale: Option<f64>, centre: Option<(f64, f64)>) -> anyhow::Result<()> {
    let ids: Vec<String> = turns.iter().map(|(id, _)| id.clone()).collect();
    let points = crate::preview::object_points(src, &ids)?;
    let item = regex::Regex::new(r#"<item\b[^>]*>"#)?;
    let object_id = regex::Regex::new(r#"\bobjectid="([^"]*)""#)?;
    let transform = regex::Regex::new(r#"\btransform="([^"]*)""#)?;
    rewrite(src, dest, &["3D/3dmodel.model"], |_, text| {
        let edited = item.replace_all(&text, |m: &regex::Captures| {
            let tag = &m[0];
            let Some((id, turn)) = object_id.captures(tag).and_then(|c| turns.iter().find(|(id, _)| *id == c[1])) else {
                return tag.to_string();
            };
            let current = transform.captures(tag).map(|c| c[1].to_string());
            let pts = points.get(id).map(Vec::as_slice).unwrap_or(&[]);
            let mut raw = current.clone().unwrap_or_else(|| "1 0 0 0 1 0 0 0 1 0 0 0".into());
            if let Some(s) = scale {
                // Keep the translation, drop the orientation.
                let t: Vec<&str> = raw.split_whitespace().skip(9).collect();
                raw = format!("{s} 0 0 0 {s} 0 0 0 {s} {}", if t.len() == 3 { t.join(" ") } else { "0 0 0".into() });
            }
            let mut turned = turn_transform(&raw, turn, pts);
            if let Some(c) = centre {
                turned = centre_footprint(&turned, pts, c);
            }
            turned = shift_transform(&turned, turn.dx, turn.dy);
            match current {
                Some(_) => transform.replace(tag, format!(r#"transform="{turned}""#).as_str()).into_owned(),
                None => tag.replacen("<item", &format!(r#"<item transform="{turned}""#), 1),
            }
        });
        Ok(edited.into_owned().into_bytes())
    })
}

/// Where a project keeps settings that only apply between two heights.
const HEIGHT_RANGES: &str = "Metadata/layer_config_ranges.xml";

/// Copies the project with everything on `plates` at another size (1.5 = 150 %).
/// Objects and the distances between them scale together, about the middle of
/// the plate's footprint as the file has it and the plate's surface, so parts
/// keep fitting each other. What happens at a height (pauses, filament changes,
/// the project's own layer heights, settings by height) follows along; without
/// that it stays at the old height, and OrcaSlicer drops the layer heights
/// (checked on 2.4.2, 2026-12-27).
///
/// Copies of the plate's objects on other plates get the size too, since later
/// steps work per object, but stay where they are: moved towards this plate's
/// middle they'd be printed along with it.
pub fn scale_plates(src: &Path, dest: &Path, plates: &[u32], factor: f64) -> anyhow::Result<()> {
    let (model, settings) = {
        let mut zip = open(src)?;
        (read_text(&mut zip, "3D/3dmodel.model").unwrap_or_default(), read_text(&mut zip, MODEL_SETTINGS).unwrap_or_default())
    };
    let item = regex::Regex::new(r#"<item\b[^>]*>"#)?;
    let object_id = regex::Regex::new(r#"\bobjectid=["']([^"']*)["']"#)?;
    let transform = regex::Regex::new(r#"\btransform=["']([^"']*)["']"#)?;
    // (object, transform) of each build item.
    let items: Vec<(String, [f64; 12])> = item
        .find_iter(&model)
        .map(|m| {
            let id = object_id.captures(m.as_str()).map(|c| c[1].to_string()).unwrap_or_default();
            (id, transform.captures(m.as_str()).map_or(IDENTITY, |c| numbers(&c[1])))
        })
        .collect();
    let on_plates = plate_instances(&settings, plates)?;
    // Which items each plate has; a file without plates is one plate.
    let groups: Vec<Vec<usize>> = match &on_plates {
        None => vec![(0..items.len()).collect()],
        Some(plates) => plates
            .iter()
            .map(|instances| {
                instances.iter().filter_map(|(id, n)| items.iter().enumerate().filter(|(_, (i, _))| i == id).nth(*n).map(|(at, _)| at)).collect()
            })
            .collect(),
    };
    // Rather no print than one at the old size.
    if groups.iter().any(Vec::is_empty) {
        anyhow::bail!("this file can't be printed at another size: AirSlice can't tell which objects are on the plate");
    }
    let mut ids: Vec<String> = groups.iter().flatten().map(|i| items[*i].0.clone()).collect();
    ids.sort();
    ids.dedup();
    let points = crate::preview::object_points(src, &ids)?;
    // The middle each item on the plates is scaled about.
    let mut middles: HashMap<usize, (f64, f64)> = HashMap::new();
    for group in &groups {
        let mut e = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
        for (id, m) in group.iter().map(|i| &items[*i]) {
            let at = |v: [f64; 4]| [v[0] + m[9], v[1] + m[10], v[2] + m[9], v[3] + m[10]];
            // Without points (no mesh found) its origin has to do.
            let b = at(points.get(id).and_then(|p| extent(&m[..9].try_into().unwrap(), p)).map_or([0.0; 4], |x| [x[0], x[1], x[3], x[4]]));
            e = [e[0].min(b[0]), e[1].min(b[1]), e[2].max(b[2]), e[3].max(b[3])];
        }
        for i in group {
            middles.entry(*i).or_insert(((e[0] + e[2]) / 2.0, (e[1] + e[3]) / 2.0));
        }
    }
    // OrcaSlicer numbers objects in the order build items first name them.
    let mut order: Vec<&str> = Vec::new();
    for (id, _) in &items {
        if !order.contains(&id.as_str()) {
            order.push(id);
        }
    }
    let scaled_number = |n: &str| n.trim().parse::<usize>().ok().and_then(|n| order.get(n.checked_sub(1)?)).is_some_and(|id| ids.iter().any(|i| i == id));

    let (first, layer) = file_layers(src);
    let range_object = regex::Regex::new(r#"(?s)<object\b[^>]*\bid="([^"]*)"[^>]*>.*?</object>"#)?;
    let range_z = regex::Regex::new(r#"\b(min_z|max_z)="([^"]*)""#)?;
    rewrite(src, dest, &["3D/3dmodel.model", CUSTOM_GCODE, LAYER_PROFILE, HEIGHT_RANGES], |name, text| {
        Ok(match name {
            CUSTOM_GCODE => edit_change_heights(&text, on_plates.is_some().then_some(plates), |z| scaled_change(z, first, layer, factor))?,
            LAYER_PROFILE => text
                .lines()
                .map(|line| match line.split_once('|') {
                    // object_id=<n>|z;height;z;height…
                    Some((head, list)) if head.trim().strip_prefix("object_id=").is_some_and(scaled_number) => {
                        let values: Vec<String> = list
                            .split(';')
                            .enumerate()
                            .map(|(i, v)| match v.trim().parse::<f64>() {
                                Ok(z) if i % 2 == 0 => number(z * factor),
                                _ => v.to_string(),
                            })
                            .collect();
                        format!("{head}|{}\n", values.join(";"))
                    }
                    _ => format!("{line}\n"),
                })
                .collect(),
            HEIGHT_RANGES => range_object
                .replace_all(&text, |o: &regex::Captures| {
                    if !scaled_number(&o[1]) {
                        return o[0].to_string();
                    }
                    range_z
                        .replace_all(&o[0], |c: &regex::Captures| match c[2].parse::<f64>() {
                            Ok(z) => format!(r#"{}="{}""#, &c[1], number(z * factor)),
                            Err(_) => c[0].to_string(),
                        })
                        .into_owned()
                })
                .into_owned(),
            _ => {
                let mut at = 0..items.len();
                item.replace_all(&text, |m: &regex::Captures| {
                    let tag = &m[0];
                    let Some((n, (id, from))) = at.next().map(|n| (n, &items[n])) else { return tag.to_string() };
                    if !ids.contains(id) {
                        return tag.to_string();
                    }
                    let (cx, cy) = middles.get(&n).copied().unwrap_or((from[9], from[10]));
                    let current = transform.captures(tag);
                    let mut v = from.map(|n| n * factor);
                    v[9] += cx * (1.0 - factor);
                    v[10] += cy * (1.0 - factor);
                    let scaled = format!(r#"transform="{}""#, v.map(number).join(" "));
                    match current {
                        Some(_) => transform.replace(tag, scaled.as_str()).into_owned(),
                        None => tag.replacen("<item", &format!("<item {scaled}"), 1),
                    }
                })
                .into_owned()
            }
        }
        .into_bytes())
    })
}

const IDENTITY: [f64; 12] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0];

/// A 3MF transform's twelve numbers; no change when it doesn't have them.
fn numbers(raw: &str) -> [f64; 12] {
    raw.split_whitespace().filter_map(|v| v.parse().ok()).collect::<Vec<f64>>().try_into().unwrap_or(IDENTITY)
}

fn number(v: f64) -> String {
    let t = format!("{v:.9}");
    let t = t.trim_end_matches('0').trim_end_matches('.');
    if t == "-0" { "0".into() } else { t.into() }
}

/// Per plate, its (object id, which of the object's build items).
type Instances = Vec<Vec<(String, usize)>>;

/// What stands on each of `plates`; `None` when the file has no plates.
fn plate_instances(settings: &str, plates: &[u32]) -> anyhow::Result<Option<Instances>> {
    let block = regex::Regex::new(r#"(?s)<plate>.*?</plate>"#)?;
    let instance = regex::Regex::new(r#"(?s)<model_instance>.*?</model_instance>"#)?;
    let value = |text: &str, key: &str| regex::Regex::new(&format!(r#"key="{key}"\s+value="([^"]*)""#)).ok()?.captures(text).map(|c| c[1].to_string());
    let blocks: Vec<&str> = block.find_iter(settings).map(|b| b.as_str()).collect();
    if blocks.is_empty() {
        return Ok(None);
    }
    let found = plates.iter().map(|p| {
        let of_plate = blocks.iter().find(|b| value(b, "plater_id").and_then(|v| v.parse().ok()) == Some(*p));
        let of_plate = of_plate.into_iter().flat_map(|b| instance.find_iter(b));
        of_plate.filter_map(|i| Some((value(i.as_str(), "object_id")?, value(i.as_str(), "instance_id").and_then(|v| v.parse().ok()).unwrap_or(0)))).collect()
    });
    Ok(Some(found.collect()))
}

/// Changes the heights (`top_z`) of the pauses and filament changes on `plates`
/// (`None`: on every plate).
fn edit_change_heights(text: &str, plates: Option<&[u32]>, new: impl Fn(f64) -> f64) -> anyhow::Result<String> {
    let block = regex::Regex::new(r#"(?s)<plate>.*?</plate>"#)?;
    let id = regex::Regex::new(r#"<plate_info\b[^>]*\bid="(\d+)""#)?;
    let top = regex::Regex::new(r#"\btop_z="([^"]*)""#)?;
    Ok(block
        .replace_all(text, |b: &regex::Captures| {
            // A block that doesn't say its plate is the first one's.
            let plate = id.captures(&b[0]).and_then(|c| c[1].parse().ok()).unwrap_or(1);
            if plates.is_some_and(|p| !p.contains(&plate)) {
                return b[0].to_string();
            }
            top.replace_all(&b[0], |c: &regex::Captures| match c[1].parse::<f64>() {
                Ok(z) => format!(r#"top_z="{}""#, number(new(z))),
                Err(_) => c[0].to_string(),
            })
            .into_owned()
        })
        .into_owned())
}

/// The heights (mm) of the pauses and filament changes on `plate`.
fn change_heights(text: &str, plates: Option<&[u32]>) -> Vec<f64> {
    let found = std::cell::RefCell::new(Vec::new());
    let _ = edit_change_heights(text, plates, |z| {
        found.borrow_mut().push(z);
        z
    });
    found.into_inner()
}

/// The first and other layers' height a project was made with, mm.
pub fn file_layers(path: &Path) -> (f64, f64) {
    let layers = |key| project_setting(path, key).and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| *v > 0.0);
    let layer = layers("layer_height").unwrap_or(0.2);
    (layers("initial_layer_print_height").unwrap_or(layer), layer)
}

/// A pause or filament change at `top_z` comes *before* the layer that ends
/// there (OrcaSlicer 2.4.2, 2026-12-27), so what's printed by then is a layer
/// less, and that is the height to scale.
fn scaled_change(top_z: f64, first: f64, layer: f64, factor: f64) -> f64 {
    if top_z <= first + 1e-6 { top_z } else { (top_z - layer) * factor + layer }
}

/// Copies the project with the pauses and filament changes on `plate` put on
/// the layers it will be sliced with (`first`, `layer`); the project was made
/// with `made` (`file_layers`). A layer has a pocket's roof when its middle is
/// above the pocket, so the nearest layer is the last one before it closes.
/// Gives the heights printed by then; none, and no copy, without any changes.
pub fn snap_changes(src: &Path, dest: &Path, plate: u32, made: (f64, f64), first: f64, layer: f64) -> anyhow::Result<Vec<f64>> {
    let mut zip = open(src)?;
    let Some(text) = read_text(&mut zip, CUSTOM_GCODE) else { return Ok(vec![]) };
    let on = read_text(&mut zip, MODEL_SETTINGS).is_some_and(|s| s.contains("<plate>")).then_some([plate]);
    let on = on.as_ref().map(|p| p.as_slice());
    if first <= 0.0 || layer <= 0.0 || change_heights(&text, on).is_empty() {
        return Ok(vec![]);
    }
    let printed = |top_z: f64| {
        let z = if top_z <= made.0 + 1e-6 { 0.0 } else { top_z - made.1 };
        if z <= first / 2.0 { 0.0 } else { first + ((z - first) / layer - 0.5 - 1e-6).ceil().max(0.0) * layer }
    };
    let heights = change_heights(&text, on).into_iter().map(printed).collect();
    let text = edit_change_heights(&text, on, |z| match printed(z) {
        0.0 => first,
        done => done + layer,
    })?;
    rewrite(src, dest, &[CUSTOM_GCODE], |_, _| Ok(text.clone().into_bytes()))?;
    Ok(heights)
}

/// Some objects have a layer height of their own, for all or part of their height.
pub fn has_own_layers(path: &Path) -> bool {
    let Ok(mut zip) = open(path) else { return false };
    read_text(&mut zip, HEIGHT_RANGES).is_some_and(|t| t.contains(r#""layer_height""#)) || read_text(&mut zip, MODEL_SETTINGS).is_some_and(|t| t.contains(r#"key="layer_height""#))
}

/// `plate` has pauses or filament changes at a height.
pub fn has_changes(path: &Path, plate: u32) -> bool {
    let Ok(mut zip) = open(path) else { return false };
    let paged = read_text(&mut zip, MODEL_SETTINGS).is_some_and(|s| s.contains("<plate>"));
    read_text(&mut zip, CUSTOM_GCODE).is_some_and(|t| !change_heights(&t, paged.then_some(&[plate][..])).is_empty())
}

/// Something on `plates` belongs to a height: a pause, a filament change, layer
/// heights of its own or settings for part of the height.
/// The last two count for any plate: they go by object number, and taking plates
/// out (`single_plate`) shifts those.
pub fn has_height_content(path: &Path, plates: &[u32]) -> bool {
    let Ok(mut zip) = open(path) else { return false };
    has_layer_profile(path)
        || read_text(&mut zip, HEIGHT_RANGES).is_some_and(|t| t.contains("<range"))
        || plates.iter().any(|p| has_changes(path, *p))
}

/// Every build item of the file (a mesh exported to a project) turned the same
/// way from the mesh's own orientation at `scale`: OrcaSlicer turns an STL
/// 180° around Z when it imports one (seen on 2.4.2, 2026-12-16), which the
/// preview, showing the file as it is, doesn't do.
/// With `centre`, the footprint's middle goes there (OrcaSlicer's arrange
/// would turn the model around Z to fit it better, so it isn't used).
pub fn rotate_all(src: &Path, dest: &Path, turn: Turn, scale: f64, centre: Option<(f64, f64)>) -> anyhow::Result<()> {
    let model = {
        let mut zip = open(src)?;
        read_text(&mut zip, "3D/3dmodel.model").unwrap_or_default()
    };
    let item = regex::Regex::new(r#"<item\b[^>]*\bobjectid="([^"]*)""#)?;
    let mut ids: Vec<String> = item.captures_iter(&model).map(|c| c[1].to_string()).collect();
    ids.dedup();
    let turns: Vec<(String, Turn)> = ids.into_iter().map(|id| (id, turn)).collect();
    turn_items(src, dest, &turns, Some(scale), centre)
}

/// The transform moved by `dx`, `dy` mm.
fn shift_transform(raw: &str, dx: f64, dy: f64) -> String {
    if dx == 0.0 && dy == 0.0 {
        return raw.to_string();
    }
    let mut parts: Vec<String> = raw.split_whitespace().map(str::to_string).collect();
    if parts.len() != 12 {
        return raw.to_string();
    }
    for (i, d) in [(9, dx), (10, dy)] {
        let v: f64 = parts[i].parse().unwrap_or(0.0);
        parts[i] = format!("{:.6}", v + d);
    }
    parts.join(" ")
}

/// A plain 3MF (from a CAD program): no Bambu/Orca project settings, so no plates
/// and OrcaSlicer lays its objects out by itself. (`prepare_plain` may have given
/// it model settings for the colours of its parts; it is still plain.)
pub fn is_plain(path: &Path) -> bool {
    open(path).is_ok_and(|z| z.index_for_name(PROJECT_SETTINGS).is_none() && (z.index_for_name(MODEL_SETTINGS).is_none() || z.index_for_name(PLAIN_COLOURS).is_some()))
}

/// Where `prepare_plain` keeps the colour of each filament slot it made.
const PLAIN_COLOURS: &str = "Metadata/airslice_colours.json";

/// The filament slots `prepare_plain` gave a plain 3MF, as `#RRGGBB`.
pub fn plain_colours(path: &Path) -> Vec<String> {
    open(path).ok().and_then(|mut z| read_text(&mut z, PLAIN_COLOURS)).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// Gets a plain 3MF ready, in place: joins overlapping parts into one object
/// and gives each colour of its parts a filament slot. Returns (parts joined,
/// filament slots made).
pub fn prepare_plain(path: &Path) -> anyhow::Result<(usize, usize)> {
    if !is_plain(path) {
        return Ok((0, 0));
    }
    let joined = join_touching(path)?;
    Ok((joined, colour_slots(path)?))
}

/// A plain 3MF colours its objects with `<basematerials>` (`pid`/`pindex`),
/// which OrcaSlicer 2.4.2 ignores: it prints everything with the first
/// filament (checked 2026-12-16). A part's `extruder` in Bambu-style model
/// settings does work, so each colour becomes a slot there, in order of first
/// use. Leaves files with model settings, or with fewer than two colours, alone.
fn colour_slots(path: &Path) -> anyhow::Result<usize> {
    let (model, has_settings) = {
        let mut zip = open(path)?;
        (read_text(&mut zip, "3D/3dmodel.model").unwrap_or_default(), zip.index_for_name(MODEL_SETTINGS).is_some())
    };
    if has_settings {
        return Ok(0);
    }
    let attr = |tag: &str, name: &str| regex::Regex::new(&format!(r#"\b{name}="([^"]*)""#)).unwrap().captures(tag).map(|c| c[1].to_string());
    // basematerials id → colours
    let mut materials: HashMap<String, Vec<String>> = HashMap::new();
    let base = regex::Regex::new(r#"<(?:\w+:)?base\b[^>]*>"#)?;
    for g in regex::Regex::new(r#"(?s)<(?:\w+:)?basematerials\b([^>]*)>(.*?)</(?:\w+:)?basematerials>"#)?.captures_iter(&model) {
        let Some(id) = attr(&g[1], "id") else { continue };
        let colours = base
            .find_iter(&g[2])
            .map(|b| attr(b.as_str(), "displaycolor").map(|c| c.chars().take(7).collect::<String>().to_uppercase()).unwrap_or_default())
            .collect();
        materials.insert(id, colours);
    }
    if materials.is_empty() {
        return Ok(0);
    }
    struct Obj {
        name: Option<String>,
        colour: Option<String>,
        components: Vec<String>,
    }
    let mut objects: HashMap<String, Obj> = HashMap::new();
    let object_re = regex::Regex::new(r#"(?s)<object\b([^>]*?)(?:/>|>(.*?)</object>)"#)?;
    for o in object_re.captures_iter(&model) {
        let Some(id) = attr(&o[1], "id") else { continue };
        let colour = attr(&o[1], "pid")
            .zip(attr(&o[1], "pindex").and_then(|i| i.parse::<usize>().ok()))
            .and_then(|(pid, i)| materials.get(&pid)?.get(i).cloned())
            .filter(|c| c.len() == 7);
        let components = o.get(2).map(|b| regex::Regex::new(r#"<component\b[^>]*>"#).unwrap().find_iter(b.as_str()).filter_map(|c| attr(c.as_str(), "objectid")).collect()).unwrap_or_default();
        objects.insert(id, Obj { name: attr(&o[1], "name"), colour, components });
    }
    let items: Vec<String> = plain_objects(&model).into_iter().map(|o| o.id).collect();
    let mut slots: Vec<String> = Vec::new();
    let mut slot = |c: &Option<String>| -> u32 {
        let Some(c) = c else { return 1 };
        let i = slots.iter().position(|s| s == c).unwrap_or_else(|| {
            slots.push(c.clone());
            slots.len() - 1
        });
        i as u32 + 1
    };
    let esc = |t: &str| quick_xml::escape::escape(t).into_owned();
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<config>\n");
    for id in &items {
        let Some(o) = objects.get(id) else { continue };
        let name = o.name.clone().unwrap_or_else(|| format!("Object {id}"));
        if o.components.is_empty() {
            let e = slot(&o.colour);
            xml.push_str(&format!("  <object id=\"{id}\">\n    <metadata key=\"name\" value=\"{}\"/>\n    <metadata key=\"extruder\" value=\"{e}\"/>\n  </object>\n", esc(&name)));
            continue;
        }
        let parts: Vec<(String, String, u32)> = o
            .components
            .iter()
            .map(|c| {
                let part = objects.get(c);
                let colour = part.and_then(|p| p.colour.clone()).or_else(|| o.colour.clone());
                (c.clone(), part.and_then(|p| p.name.clone()).unwrap_or_else(|| name.clone()), slot(&colour))
            })
            .collect();
        xml.push_str(&format!("  <object id=\"{id}\">\n    <metadata key=\"name\" value=\"{}\"/>\n    <metadata key=\"extruder\" value=\"{}\"/>\n", esc(&name), parts.first().map(|p| p.2).unwrap_or(1)));
        for (pid, pname, e) in parts {
            xml.push_str(&format!("    <part id=\"{pid}\" subtype=\"normal_part\">\n      <metadata key=\"name\" value=\"{}\"/>\n      <metadata key=\"extruder\" value=\"{e}\"/>\n    </part>\n", esc(&pname)));
        }
        xml.push_str("  </object>\n");
    }
    xml.push_str("</config>\n");
    if slots.len() < 2 {
        return Ok(0);
    }
    let tmp = path.with_extension("colours.3mf");
    {
        let mut zip = open(path)?;
        let mut w = zip::ZipWriter::new(std::fs::File::create(&tmp)?);
        for i in 0..zip.len() {
            w.raw_copy_file(zip.by_index_raw(i)?)?;
        }
        let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        w.start_file(MODEL_SETTINGS, opts)?;
        std::io::Write::write_all(&mut w, xml.as_bytes())?;
        w.start_file(PLAIN_COLOURS, opts)?;
        std::io::Write::write_all(&mut w, serde_json::to_string(&slots)?.as_bytes())?;
        w.finish()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(slots.len())
}

/// The objects of a plain 3MF's build, in order: (id, name).
fn plain_objects(model: &str) -> Vec<PlateObject> {
    let object = regex::Regex::new(r#"<object\b[^>]*>"#).unwrap();
    let attr = |tag: &str, name: &str| regex::Regex::new(&format!(r#"\b{name}="([^"]*)""#)).unwrap().captures(tag).map(|c| c[1].to_string());
    let names: HashMap<String, String> = object
        .find_iter(model)
        .filter_map(|m| Some((attr(m.as_str(), "id")?, attr(m.as_str(), "name").filter(|n| !n.trim().is_empty())?)))
        .collect();
    let item = regex::Regex::new(r#"<item\b[^>]*>"#).unwrap();
    let mut out: Vec<PlateObject> = Vec::new();
    for m in item.find_iter(model) {
        let Some(id) = attr(m.as_str(), "objectid") else { continue };
        if out.iter().any(|o| o.id == id) {
            continue;
        }
        let name = names.get(&id).map(|n| quick_xml::escape::unescape(n).map(|c| c.into_owned()).unwrap_or_else(|_| n.clone())).unwrap_or_else(|| format!("Object {id}"));
        out.push(PlateObject { id, name });
    }
    out
}

/// Joins the build items of a plain 3MF whose footprints overlap into one
/// object (with components), in place. A CAD export of a donut with its icing
/// and sprinkles as separate bodies otherwise gets them laid out side by side
/// by OrcaSlicer, and kept in place they make it refuse the "G-code conflicts".
/// Returns how many items were joined.
fn join_touching(path: &Path) -> anyhow::Result<usize> {
    if !is_plain(path) {
        return Ok(0);
    }
    let model = {
        let mut zip = open(path)?;
        read_text(&mut zip, "3D/3dmodel.model").unwrap_or_default()
    };
    // Production-extension paths or nested components: leave the file alone.
    if model.contains("p:path=") {
        return Ok(0);
    }
    let item_re = regex::Regex::new(r#"(?s)<item\b[^>]*?(?:/>|>.*?</item>)"#)?;
    let attr = |tag: &str, name: &str| regex::Regex::new(&format!(r#"\b{name}="([^"]*)""#)).unwrap().captures(tag).map(|c| c[1].to_string());
    let items: Vec<(std::ops::Range<usize>, String, Option<String>)> = item_re
        .find_iter(&model)
        .filter_map(|m| Some((m.range(), attr(m.as_str(), "objectid")?, attr(m.as_str(), "transform"))))
        .collect();
    if items.len() < 2 {
        return Ok(0);
    }
    let ids: Vec<String> = items.iter().map(|i| i.1.clone()).collect();
    let points = crate::preview::object_points(path, &ids)?;
    // Only objects that are meshes themselves can become components.
    let mesh_object = |id: &str| regex::Regex::new(&format!(r#"(?s)<object\b[^>]*\bid="{}"[^>]*>\s*<mesh"#, regex::escape(id))).unwrap().is_match(&model);
    let boxes: Vec<Option<[f64; 6]>> = items
        .iter()
        .map(|(_, id, tf)| {
            let m: Vec<f64> = tf.as_deref().unwrap_or("1 0 0 0 1 0 0 0 1 0 0 0").split_whitespace().filter_map(|v| v.parse().ok()).collect();
            if m.len() != 12 || !mesh_object(id) {
                return None;
            }
            let e = extent(&m[..9].try_into().unwrap(), points.get(id)?)?;
            Some([e[0] + m[9], e[1] + m[10], e[2] + m[11], e[3] + m[9], e[4] + m[10], e[5] + m[11]])
        })
        .collect();
    // Union of items whose footprints overlap.
    let mut group: Vec<usize> = (0..items.len()).collect();
    fn root(g: &mut [usize], mut i: usize) -> usize {
        while g[i] != i {
            g[i] = g[g[i]];
            i = g[i];
        }
        i
    }
    for a in 0..items.len() {
        for b in a + 1..items.len() {
            let (Some(p), Some(q)) = (boxes[a], boxes[b]) else { continue };
            if p[0] < q[3] && q[0] < p[3] && p[1] < q[4] && q[1] < p[4] {
                let (ra, rb) = (root(&mut group, a), root(&mut group, b));
                group[rb] = ra;
            }
        }
    }
    let roots: Vec<usize> = (0..items.len()).map(|i| root(&mut group, i)).collect();
    let mut next_id = regex::Regex::new(r#"<object\b[^>]*\bid="(\d+)""#)?.captures_iter(&model).filter_map(|c| c[1].parse::<u64>().ok()).max().unwrap_or(0) + 1;
    let mut new_objects = String::new();
    // Item index → its replacement text.
    let mut replace: HashMap<usize, String> = HashMap::new();
    let mut joined = 0;
    for r in 0..items.len() {
        let members: Vec<usize> = (0..items.len()).filter(|i| roots[*i] == r).collect();
        if members.len() < 2 {
            continue;
        }
        let name = plain_objects(&model).into_iter().find(|o| o.id == items[members[0]].1).map(|o| o.name).unwrap_or_else(|| "Model".into());
        new_objects.push_str(&format!("  <object id=\"{next_id}\" type=\"model\" name=\"{}\">\n   <components>\n", quick_xml::escape::escape(&name)));
        for &i in &members {
            let tf = items[i].2.as_ref().map(|t| format!(" transform=\"{t}\"")).unwrap_or_default();
            new_objects.push_str(&format!("    <component objectid=\"{}\"{tf}/>\n", items[i].1));
            replace.insert(i, String::new());
        }
        new_objects.push_str("   </components>\n  </object>\n");
        replace.insert(members[0], format!("<item objectid=\"{next_id}\"/>"));
        next_id += 1;
        joined += members.len();
    }
    if joined == 0 {
        return Ok(0);
    }
    let mut out = String::with_capacity(model.len() + new_objects.len());
    let mut at = 0;
    for (i, (range, _, _)) in items.iter().enumerate() {
        if let Some(text) = replace.get(&i) {
            out.push_str(&model[at..range.start]);
            out.push_str(text);
            at = range.end;
        }
    }
    out.push_str(&model[at..]);
    let Some(end) = out.find("</resources>") else { return Ok(0) };
    out.insert_str(end, &new_objects);
    let tmp = path.with_extension("joining.3mf");
    rewrite(path, &tmp, &["3D/3dmodel.model"], |_, _| Ok(out.clone().into_bytes()))?;
    std::fs::rename(&tmp, path)?;
    Ok(joined)
}

/// Copies the file with every build item moved so the whole layout's footprint
/// is centred on `c`, as the preview shows a plain 3MF.
pub fn centre_layout(src: &Path, dest: &Path, c: (f64, f64)) -> anyhow::Result<()> {
    let model = {
        let mut zip = open(src)?;
        read_text(&mut zip, "3D/3dmodel.model").unwrap_or_default()
    };
    let item = regex::Regex::new(r#"<item\b[^>]*>"#)?;
    let object_id = regex::Regex::new(r#"\bobjectid="([^"]*)""#)?;
    let transform = regex::Regex::new(r#"\btransform="([^"]*)""#)?;
    let tags: Vec<(String, String)> = item
        .find_iter(&model)
        .filter_map(|m| Some((object_id.captures(m.as_str())?[1].to_string(), transform.captures(m.as_str()).map(|c| c[1].to_string()).unwrap_or_else(|| "1 0 0 0 1 0 0 0 1 0 0 0".into()))))
        .collect();
    let ids: Vec<String> = tags.iter().map(|t| t.0.clone()).collect();
    let points = crate::preview::object_points(src, &ids)?;
    let mut e = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
    for (id, tf) in &tags {
        let m: Vec<f64> = tf.split_whitespace().filter_map(|v| v.parse().ok()).collect();
        let Some(pts) = points.get(id) else { continue };
        if m.len() != 12 {
            continue;
        }
        if let Some(x) = extent(&m[..9].try_into().unwrap(), pts) {
            e = [e[0].min(x[0] + m[9]), e[1].min(x[1] + m[10]), e[2].max(x[3] + m[9]), e[3].max(x[4] + m[10])];
        }
    }
    if e[0] > e[2] {
        std::fs::copy(src, dest)?;
        return Ok(());
    }
    let (dx, dy) = (c.0 - (e[0] + e[2]) / 2.0, c.1 - (e[1] + e[3]) / 2.0);
    rewrite(src, dest, &["3D/3dmodel.model"], |_, text| {
        let edited = item.replace_all(&text, |m: &regex::Captures| {
            let tag = &m[0];
            match transform.captures(tag) {
                Some(t) => transform.replace(tag, format!(r#"transform="{}""#, shift_transform(&t[1], dx, dy)).as_str()).into_owned(),
                None => tag.replacen("<item", &format!(r#"<item transform="1 0 0 0 1 0 0 0 1 {dx:.6} {dy:.6} 0""#), 1),
            }
        });
        Ok(edited.into_owned().into_bytes())
    })
}

/// The transform with its translation moved so the footprint's middle is at `c`.
fn centre_footprint(raw: &str, points: &[[f32; 3]], c: (f64, f64)) -> String {
    let m: Vec<f64> = raw.split_whitespace().filter_map(|v| v.parse().ok()).collect();
    if m.len() != 12 {
        return raw.to_string();
    }
    let l: [f64; 9] = m[..9].try_into().unwrap();
    let Some(e) = extent(&l, points) else { return raw.to_string() };
    let mut parts: Vec<String> = raw.split_whitespace().map(str::to_string).collect();
    parts[9] = format!("{:.6}", c.0 - (e[0] + e[3]) / 2.0);
    parts[10] = format!("{:.6}", c.1 - (e[1] + e[4]) / 2.0);
    parts.join(" ")
}

/// A 3MF transform ("m00 m01 m02 m10 … m32", points as rows: p·L + t) turned
/// by `turn`, re-placed as `rotate_objects` says from the object's `points`.
fn turn_transform(raw: &str, turn: &Turn, points: &[[f32; 3]]) -> String {
    let mut m: Vec<f64> = raw.split_whitespace().filter_map(|v| v.parse().ok()).collect();
    if m.len() != 12 {
        m = vec![1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0];
    }
    let old: [f64; 9] = m[..9].try_into().unwrap();
    // Row-vector rotations: X first, then Y, then Z.
    let (sx, cx) = turn.x.to_radians().sin_cos();
    let (sy, cy) = turn.y.to_radians().sin_cos();
    let (sz, cz) = turn.z.to_radians().sin_cos();
    let rx = [1.0, 0.0, 0.0, 0.0, cx, sx, 0.0, -sx, cx];
    let ry = [cy, 0.0, -sy, 0.0, 1.0, 0.0, sy, 0.0, cy];
    let rz = [cz, sz, 0.0, -sz, cz, 0.0, 0.0, 0.0, 1.0];
    let new = mul3(&mul3(&mul3(&old, &rx), &ry), &rz);
    m[..9].copy_from_slice(&new);
    if let (Some(a), Some(b)) = (extent(&old, points), extent(&new, points)) {
        m[9] += (a[0] + a[3]) / 2.0 - (b[0] + b[3]) / 2.0;
        m[10] += (a[1] + a[4]) / 2.0 - (b[1] + b[4]) / 2.0;
        m[11] += a[2] - b[2];
    }
    m.iter()
        .map(|v| {
            let v = if v.abs() < 1e-9 { 0.0 } else { *v };
            let t = format!("{v:.6}");
            let t = t.trim_end_matches('0').trim_end_matches('.');
            if t == "-0" { "0".to_string() } else { t.to_string() }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn mul3(a: &[f64; 9], b: &[f64; 9]) -> [f64; 9] {
    let mut r = [0.0; 9];
    for i in 0..3 {
        for j in 0..3 {
            r[i * 3 + j] = (0..3).map(|k| a[i * 3 + k] * b[k * 3 + j]).sum();
        }
    }
    r
}

/// [minx, miny, minz, maxx, maxy, maxz] of `points` · `l` (no translation).
fn extent(l: &[f64; 9], points: &[[f32; 3]]) -> Option<[f64; 6]> {
    if points.is_empty() {
        return None;
    }
    let mut e = [f64::MAX, f64::MAX, f64::MAX, f64::MIN, f64::MIN, f64::MIN];
    for p in points {
        let (x, y, z) = (p[0] as f64, p[1] as f64, p[2] as f64);
        for j in 0..3 {
            let v = x * l[j] + y * l[3 + j] + z * l[6 + j];
            e[j] = e[j].min(v);
            e[3 + j] = e[3 + j].max(v);
        }
    }
    Some(e)
}

/// How many filaments a project has.
pub fn filament_count(path: &Path) -> Option<usize> {
    let mut zip = open(path).ok()?;
    let v: serde_json::Value = serde_json::from_str(&read_text(&mut zip, PROJECT_SETTINGS)?).ok()?;
    v.get("filament_colour")?.as_array().map(Vec::len)
}

/// Copies the project with the objects of `plates` (and only those) on plate 1,
/// `copies` times, and room for `extra_slots` more filaments. OrcaSlicer's arrange
/// gathers every plate's objects onto one, it has no way to repeat a project
/// without slicing it, and it crashes when given more filaments than the project
/// has. Other objects keep their mesh files but lose their build item, settings
/// and assembly entries; removing only some of those fails to load.
pub fn single_plate(src: &Path, dest: &Path, plates: &[u32], copies: u32, extra_slots: usize) -> anyhow::Result<()> {
    let copies = copies.max(1) as usize;
    let plate_block = regex::Regex::new(r#"(?s)\s*<plate>.*?</plate>"#)?;
    let plater_id = regex::Regex::new(r#"key="plater_id" value="(\d+)""#)?;
    let instance_block = regex::Regex::new(r#"(?s)\s*<model_instance>.*?</model_instance>"#)?;
    let instance_id = regex::Regex::new(r#"(key="instance_id" value=")\d+"#)?;
    let object_id = regex::Regex::new(r#"key="object_id" value="([^"]*)""#)?;
    let number_of = |block: &str| plater_id.captures(block).and_then(|c| c[1].parse::<u32>().ok());
    let settings = {
        let mut zip = open(src)?;
        read_text(&mut zip, MODEL_SETTINGS).unwrap_or_default()
    };
    // The plate's instances, repeated. Without plates in the file, everything is on the one plate.
    let chosen: Vec<&str> = plates.iter().filter_map(|p| plate_block.find_iter(&settings).map(|b| b.as_str()).find(|b| number_of(b) == Some(*p))).collect();
    let instances: Vec<&str> = chosen.iter().flat_map(|b| instance_block.find_iter(b).map(|m| m.as_str())).collect();
    let keep: Option<Vec<String>> = (!chosen.is_empty()).then(|| instances.iter().filter_map(|i| object_id.captures(i).map(|c| c[1].to_string())).collect());
    let merged_plate = chosen.first().map(|first| {
        let bare = instance_block.replace_all(first, "");
        let numbered = plater_id.replace(&bare, r#"key="plater_id" value="1""#);
        let mut all = String::new();
        for copy in 0..copies {
            for i in &instances {
                all.push_str(&instance_id.replace(i, |c: &regex::Captures| format!("{}{copy}", &c[1])));
            }
        }
        numbered.replace("</plate>", &format!("{all}\n  </plate>"))
    });
    let object = regex::Regex::new(r#"(?s)\s*<object id="([^"]*)">.*?</object>"#)?;
    let assembled = regex::Regex::new(r#"\s*<assemble_item object_id="([^"]*)"[^>]*/>"#)?;
    let item = regex::Regex::new(r#"\s*<item objectid="([^"]*)"[^>]*/>"#)?;
    let kept = |c: &regex::Captures, keep: &[String]| if keep.contains(&c[1].to_string()) { c[0].to_string() } else { String::new() };
    rewrite(src, dest, &[MODEL_SETTINGS, "3D/3dmodel.model", PROJECT_SETTINGS], |name, text| {
        Ok(match (name, &keep) {
            (PROJECT_SETTINGS, _) => {
                let mut v: serde_json::Value = serde_json::from_str(&text).context("reading project settings")?;
                pad_filaments(&mut v, extra_slots);
                serde_json::to_vec_pretty(&v)?
            }
            (MODEL_SETTINGS, Some(keep)) => {
                let mut placed = false;
                let text = plate_block.replace_all(&text, |p: &regex::Captures| {
                    if placed || !plates.contains(&number_of(&p[0]).unwrap_or(0)) {
                        return String::new();
                    }
                    placed = true;
                    merged_plate.clone().unwrap_or_default()
                });
                let text = object.replace_all(&text, |c: &regex::Captures| kept(c, keep));
                assembled
                    .replace_all(&text, |c: &regex::Captures| {
                        let line = kept(c, keep);
                        // Each copy needs the object's own assembly entry; a part's has no instance.
                        if line.contains(r#"instance_id="0""#) { (0..copies).map(|n| line.replace(r#"instance_id="0""#, &format!(r#"instance_id="{n}""#))).collect::<String>() } else { line }
                    })
                    .into_owned()
                    .into_bytes()
            }
            (_, Some(keep)) => item.replace_all(&text, |c: &regex::Captures| kept(c, keep).repeat(copies)).into_owned().into_bytes(),
            (_, None) => text.into_bytes(),
        })
    })
}

/// How many objects each plate of a project holds, in plate order.
pub fn plate_instance_counts(path: &Path) -> Vec<u32> {
    let Ok(mut zip) = open(path) else { return vec![] };
    let settings = read_text(&mut zip, MODEL_SETTINGS).unwrap_or_default();
    let Ok(block) = regex::Regex::new(r#"(?s)<plate>.*?</plate>"#) else { return vec![] };
    block.find_iter(&settings).map(|b| b.as_str().matches("<model_instance>").count() as u32).collect()
}

/// Make room for more filaments in project settings: per-filament values copy
/// the last filament's, and the flush tables grow.
fn pad_filaments(v: &mut serde_json::Value, extra: usize) {
    use serde_json::Value;
    let Some(map) = v.as_object_mut() else { return };
    let n = map.get("filament_colour").and_then(|c| c.as_array()).map_or(0, Vec::len);
    if extra == 0 || n == 0 {
        return;
    }
    let total = n + extra;
    let text = |s: String| Value::String(s);
    for (key, value) in map.iter_mut() {
        let Some(list) = value.as_array_mut() else { continue };
        match key.as_str() {
            "filament_self_index" => *list = (1..=total).map(|i| text(i.to_string())).collect(),
            // The process's entry, one per filament, the printer's.
            "different_settings_to_system" if !list.is_empty() => {
                let at = list.len() - 1;
                list.splice(at..at, std::iter::repeat_n(text(String::new()), extra));
            }
            "flush_volumes_matrix" if list.len() == n * n => {
                let old = std::mem::take(list);
                for row in 0..total {
                    for col in 0..total {
                        list.push(match (row == col, row < n && col < n) {
                            (true, _) => text("0".into()),
                            (_, true) => old[row * n + col].clone(),
                            _ => text(DEFAULT_FLUSH.into()),
                        });
                    }
                }
            }
            "flush_volumes_vector" if list.len() == 2 * n => {
                list.extend(std::iter::repeat_n(text(DEFAULT_FLUSH_MULTIPLIER.into()), 2 * extra));
            }
            key if (crate::filament_keys::PER_FILAMENT.contains(&key) || key.starts_with("filament_")) && !list.is_empty() && list.len() % n == 0 => {
                let group = list.len() / n;
                let last: Vec<Value> = list[list.len() - group..].to_vec();
                for _ in 0..extra {
                    list.extend(last.iter().cloned());
                }
            }
            _ => {}
        }
    }
}

/// Copies the project with filament slots merged, `map[slot - 1]` being the slot
/// each one becomes: for several slots printing from one tray. Objects, parts and
/// layer changes move to the merged slot, and nothing is purged between merged
/// slots. Painted triangles keep their slot, so those still change filament, but
/// without purging.
pub fn merge_filaments(src: &Path, dest: &Path, map: &[u32]) -> anyhow::Result<()> {
    let slot_of = |old: &str| old.parse::<usize>().ok().and_then(|s| s.checked_sub(1)).and_then(|i| map.get(i)).map(u32::to_string).unwrap_or_else(|| old.to_string());
    let extruder = regex::Regex::new(r#"(<metadata key="extruder" value=")(\d+)"#)?;
    let layer_change = regex::Regex::new(r#"(\bextruder=")(\d+)"#)?;
    rewrite(src, dest, &[MODEL_SETTINGS, PROJECT_SETTINGS, CUSTOM_GCODE], |name, text| {
        Ok(match name {
            MODEL_SETTINGS => extruder.replace_all(&text, |c: &regex::Captures| format!("{}{}", &c[1], slot_of(&c[2]))).into_owned().into_bytes(),
            CUSTOM_GCODE => layer_change.replace_all(&text, |c: &regex::Captures| format!("{}{}", &c[1], slot_of(&c[2]))).into_owned().into_bytes(),
            _ => {
                let mut v: serde_json::Value = serde_json::from_str(&text).context("reading project settings")?;
                if let Some(list) = v.get_mut("flush_volumes_matrix").and_then(|m| m.as_array_mut())
                    && list.len() == map.len() * map.len() {
                        let n = map.len();
                        for row in 0..n {
                            for col in 0..n {
                                if map[row] == map[col] {
                                    list[row * n + col] = serde_json::Value::String("0".into());
                                }
                            }
                        }
                    }
                serde_json::to_vec_pretty(&v)?
            }
        })
    })
}

/// Flush volume in mm³ between a new filament and any other.
const DEFAULT_FLUSH: &str = "280";
const DEFAULT_FLUSH_MULTIPLIER: &str = "140";

/// Copies the project, setting the filament slot of each object `slot_of`
/// knows by name.
pub fn set_object_slots(src: &Path, dest: &Path, slot_of: impl Fn(&str) -> Option<u32>) -> anyhow::Result<()> {
    let object = regex::Regex::new(r#"(?s)<object id="[^"]*">.*?</object>"#)?;
    let name = regex::Regex::new(r#"<metadata key="name" value="([^"]*)""#)?;
    let extruder = regex::Regex::new(r#"(<metadata key="extruder" value=")[^"]*"#)?;
    rewrite(src, dest, &[MODEL_SETTINGS], |_, text| {
        let edited = object.replace_all(&text, |o: &regex::Captures| {
            match name.captures(&o[0]).and_then(|c| slot_of(&c[1])) {
                Some(slot) => extruder.replacen(&o[0], 1, |e: &regex::Captures| format!("{}{slot}", &e[1])).into_owned(),
                None => o[0].to_string(),
            }
        });
        Ok(edited.into_owned().into_bytes())
    })
}

/// A plate's objects as numbers in the order of the file's build items, which
/// is how OrcaSlicer numbers the files of `--export-stl` (`obj_1_…`). `None`
/// when the file doesn't say which objects are on which plate.
pub fn plate_object_numbers(path: &Path, plate: u32) -> Option<Vec<usize>> {
    let mut zip = open(path).ok()?;
    let settings = read_text(&mut zip, MODEL_SETTINGS)?;
    let model = read_text(&mut zip, "3D/3dmodel.model")?;
    let block = regex::Regex::new(r#"(?s)<plate>.*?</plate>"#).ok()?;
    let plate_id = format!(r#"key="plater_id" value="{plate}""#);
    let found = block.find_iter(&settings).find(|b| b.as_str().contains(&plate_id))?;
    let object_id = regex::Regex::new(r#"key="object_id" value="([^"]*)""#).ok()?;
    let on_plate: Vec<String> = object_id.captures_iter(found.as_str()).map(|c| c[1].to_string()).collect();
    let item = regex::Regex::new(r#"<item objectid="([^"]*)""#).ok()?;
    Some(
        item.captures_iter(&model)
            .enumerate()
            .filter(|(_, c)| on_plate.contains(&c[1].to_string()))
            .map(|(i, _)| i + 1)
            .collect(),
    )
}

const PROJECT_SETTINGS: &str = "Metadata/project_settings.config";
const CUSTOM_GCODE: &str = "Metadata/custom_gcode_per_layer.xml";
const MODEL_SETTINGS: &str = "Metadata/model_settings.config";

/// Copies a 3MF, passing the named text entries through `edit`; everything
/// else is copied as it is.
fn rewrite(src: &Path, dest: &Path, names: &[&str], mut edit: impl FnMut(&str, String) -> anyhow::Result<Vec<u8>>) -> anyhow::Result<()> {
    let mut zip = open(src)?;
    let out = std::fs::File::create(dest).with_context(|| format!("creating {}", dest.display()))?;
    let mut w = zip::ZipWriter::new(out);
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for i in 0..zip.len() {
        let name = zip.by_index_raw(i)?.name()?.into_owned();
        if names.contains(&name.as_str()) {
            let text = read_text(&mut zip, &name).unwrap_or_default();
            let data = edit(&name, text)?;
            w.start_file(name, opts)?;
            std::io::Write::write_all(&mut w, &data)?;
        } else {
            w.raw_copy_file(zip.by_index_raw(i)?)?;
        }
    }
    w.finish()?;
    Ok(())
}

/// Where OrcaSlicer keeps variable layer heights in a project.
pub const LAYER_PROFILE: &str = "Metadata/layer_heights_profile.txt";

/// Copies the project with `profile` as its variable layer heights
/// (`layers::profile_file`), or none at all.
pub fn set_layer_profile(src: &Path, dest: &Path, profile: Option<&str>) -> anyhow::Result<()> {
    let mut zip = open(src)?;
    let out = std::fs::File::create(dest).with_context(|| format!("creating {}", dest.display()))?;
    let mut w = zip::ZipWriter::new(out);
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for i in 0..zip.len() {
        let file = zip.by_index_raw(i)?;
        if file.name()?.eq_ignore_ascii_case(LAYER_PROFILE) {
            continue;
        }
        w.raw_copy_file(file)?;
    }
    if let Some(text) = profile {
        w.start_file(LAYER_PROFILE, opts)?;
        std::io::Write::write_all(&mut w, text.as_bytes())?;
    }
    w.finish()?;
    Ok(())
}

/// The project has variable layer heights of its own.
pub fn has_layer_profile(path: &Path) -> bool {
    open(path).is_ok_and(|z| z.file_names().any(|n| n.is_ok_and(|n| n.eq_ignore_ascii_case(LAYER_PROFILE))))
}

/// The settings OrcaSlicer refused, from lines like
/// `raft_first_layer_expansion: -1 not in range [0,2147483647]`.
pub fn rejected_settings(slicer_output: &str) -> Vec<String> {
    let mut keys: Vec<String> = slicer_output
        .lines()
        .filter(|l| l.contains(" not in range ["))
        .filter_map(|l| l.split_once(':').map(|(k, _)| k.trim()))
        .filter(|k| !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .map(str::to_string)
        .collect();
    keys.dedup();
    keys
}

/// The slicer's output file (first .3mf in `dir`).
pub fn find_output(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).find(|p| {
        p.extension().map(|e| e.eq_ignore_ascii_case("3mf")).unwrap_or(false)
    })
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::io::Write;

    fn two_plate_project(path: &Path) {
        let settings = r#"<config>
  <object id="4">
    <metadata key="name" value="one"/>
    <metadata key="extruder" value="1"/>
  </object>
  <object id="7">
    <metadata key="name" value="airslice-e0_1.stl"/>
    <metadata key="extruder" value="1"/>
  </object>
  <plate>
    <metadata key="plater_id" value="1"/>
    <model_instance><metadata key="object_id" value="4"/></model_instance>
  </plate>
  <plate>
    <metadata key="plater_id" value="2"/>
    <model_instance><metadata key="object_id" value="7"/></model_instance>
  </plate>
  <assemble>
   <assemble_item object_id="4" instance_id="0"/>
   <assemble_item object_id="7" instance_id="0"/>
  </assemble>
</config>"#;
        let model = r#"<build><item objectid="7" printable="1"/><item objectid="4" printable="1"/></build>"#;
        let project = serde_json::json!({
            "filament_colour": ["#111111", "#222222"],
            "nozzle_temperature": ["220", "230"],
            "filament_dev_ams_drying_time": ["1", "2", "3", "4"],
            "filament_self_index": ["1", "2"],
            "different_settings_to_system": ["process", "a", "b", "printer"],
            "flush_volumes_matrix": ["0", "5", "6", "0"],
            "flush_volumes_vector": ["1", "2", "3", "4"],
            "nozzle_diameter": ["0.4", "0.4"],
            "printable_area": ["0x0", "256x0"],
        });
        make_3mf(path, &[
            ("Metadata/model_settings.config", settings.as_bytes()),
            ("3D/3dmodel.model", model.as_bytes()),
            ("Metadata/project_settings.config", project.to_string().as_bytes()),
        ]);
    }

    fn entry(path: &Path, name: &str) -> String {
        read_text(&mut open(path).unwrap(), name).unwrap()
    }


    #[test]
    fn reads_the_authors_process_changes() {
        let v = serde_json::json!({
            "different_settings_to_system": ["enable_support;wall_loops;missing", "", "printer_key"],
            "enable_support": "1", "wall_loops": "3", "sparse_infill_density": "15%"
        });
        let got: Vec<String> = changed_process_from(&v).into_iter().map(|(k, _)| k).collect();
        assert_eq!(got, ["enable_support", "wall_loops"]);
        assert!(changed_process_from(&serde_json::json!({})).is_empty());
    }
    #[test]
    fn single_plate_keeps_one_plate_and_adds_filaments() {
        let dir = std::env::temp_dir().join(format!("as-3mf-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (src, dest) = (dir.join("a.3mf"), dir.join("b.3mf"));
        two_plate_project(&src);
        single_plate(&src, &dest, &[2], 1, 1).unwrap();

        let settings = entry(&dest, super::MODEL_SETTINGS);
        assert_eq!(settings.matches("<plate>").count(), 1);
        assert!(settings.contains(r#"key="plater_id" value="1""#));
        assert!(settings.contains(r#"<object id="7">"#) && !settings.contains(r#"<object id="4">"#));
        assert!(settings.contains(r#"assemble_item object_id="7""#) && !settings.contains(r#"assemble_item object_id="4""#));
        let model = entry(&dest, "3D/3dmodel.model");
        assert!(model.contains(r#"objectid="7""#) && !model.contains(r#"objectid="4""#));

        let v: serde_json::Value = serde_json::from_str(&entry(&dest, PROJECT_SETTINGS)).unwrap();
        let list = |k: &str| v[k].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect::<Vec<_>>();
        assert_eq!(list("filament_colour"), ["#111111", "#222222", "#222222"]);
        assert_eq!(list("nozzle_temperature"), ["220", "230", "230"]);
        assert_eq!(list("filament_dev_ams_drying_time"), ["1", "2", "3", "4", "3", "4"]);
        assert_eq!(list("filament_self_index"), ["1", "2", "3"]);
        assert_eq!(list("different_settings_to_system"), ["process", "a", "b", "", "printer"]);
        assert_eq!(list("flush_volumes_matrix"), ["0", "5", "280", "6", "0", "280", "280", "280", "0"]);
        assert_eq!(list("flush_volumes_vector").len(), 6);
        // A printer's settings aren't per filament, even at the same length.
        assert_eq!(list("nozzle_diameter").len(), 2);
        assert_eq!(list("printable_area").len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn with_plates(settings: &str, model: &[u8], project: serde_json::Value) -> Inspection {
        let dir = std::env::temp_dir().join(format!("as-3mf-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.3mf");
        make_3mf(&path, &[
            ("Metadata/model_settings.config", settings.as_bytes()),
            ("3D/Objects/o.model", model),
            ("Metadata/project_settings.config", project.to_string().as_bytes()),
        ]);
        let out = inspect(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        out
    }

    const PLATES: &str = r#"<config>
  <object id="1"><metadata key="name" value="a"/><metadata key="extruder" value="1"/></object>
  <object id="2"><metadata key="name" value="b"/><metadata key="extruder" value="2"/>
    <part id="1"><metadata key="name" value="p"/></part>
    <part id="2"><metadata key="name" value="q"/><metadata key="extruder" value="3"/></part>
  </object>
  <plate><metadata key="plater_id" value="1"/><model_instance><metadata key="object_id" value="1"/></model_instance></plate>
  <plate><metadata key="plater_id" value="2"/><model_instance><metadata key="object_id" value="2"/></model_instance></plate>
</config>"#;

    #[test]
    fn knows_each_plates_filaments() {
        let project = serde_json::json!({"filament_type": ["PLA", "PLA", "PLA", "PLA"], "filament_colour": ["#1", "#2", "#3", "#4"]});
        let out = with_plates(PLATES, b"<model/>", project.clone());
        assert_eq!(out.plates[0].filaments, Some(vec![1]));
        assert_eq!(out.plates[1].filaments, Some(vec![2, 3]));
        // A support filament counts on every plate.
        let mut with_support = project.clone();
        with_support["support_filament"] = serde_json::json!("4");
        assert_eq!(with_plates(PLATES, b"<model/>", with_support).plates[0].filaments, Some(vec![1, 4]));
        // Painting can use any filament, so it stays unknown.
        let out = with_plates(PLATES, br#"<triangle v1="0" paint_color="8"/>"#, project);
        assert_eq!(out.plates[0].filaments, None);
    }

    #[test]
    fn turns_objects_about_their_own_position() {
        let dir = std::env::temp_dir().join(format!("as-3mf-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (src, dest) = (dir.join("a.3mf"), dir.join("b.3mf"));
        let model = r#"<model><build>
  <item objectid="2" p:UUID="x" transform="1 0 0 0 1 0 0 0 1 100 50 10" printable="1"/>
  <item objectid="3" transform="1 0 0 0 1 0 0 0 1 20 20 0"/>
  <item objectid="4"/>
</build></model>"#;
        make_3mf(&src, &[("3D/3dmodel.model", model.as_bytes())]);
        let z = |z: f64| Turn { z, ..Default::default() };
        rotate_objects(&src, &dest, &[("2".into(), z(90.0)), ("4".into(), z(180.0))]).unwrap();
        let out = entry(&dest, "3D/3dmodel.model");
        // x → y, y → −x; the position stays.
        assert!(out.contains(r#"<item objectid="2" p:UUID="x" transform="0 1 0 -1 0 0 0 0 1 100 50 10" printable="1"/>"#), "{out}");
        assert!(out.contains(r#"transform="1 0 0 0 1 0 0 0 1 20 20 0""#));
        assert!(out.contains(r#"<item transform="-1 0 0 0 -1 0 0 0 1 0 0 0" objectid="4"/>"#), "{out}");
        // Turns add up with what's there.
        assert_eq!(turn_transform("0 1 0 -1 0 0 0 0 1 5 6 7", &z(90.0), &[]), "-1 0 0 0 -1 0 0 0 1 5 6 7");
        // A 10 × 20 × 4 box off-centre in its frame, standing at (100, 50) on
        // the plate: tipped forward 90° it is 20 tall, lies on the plate and
        // keeps the middle of its footprint.
        let pts: Vec<[f32; 3]> = [[0., 0., 0.], [10., 20., 4.], [0., 20., 0.], [10., 0., 4.]].to_vec();
        let out = turn_transform("1 0 0 0 1 0 0 0 1 100 50 0", &Turn { x: 90.0, ..Default::default() }, &pts);
        let v: Vec<f64> = out.split(' ').map(|x| x.parse().unwrap()).collect();
        let l: [f64; 9] = v[..9].try_into().unwrap();
        let e = extent(&l, &pts).unwrap();
        assert_eq!((e[2] + v[11], e[5] + v[11]), (0.0, 20.0), "{out}");
        assert_eq!(((e[0] + e[3]) / 2.0 + v[9], (e[1] + e[4]) / 2.0 + v[10]), (105.0, 60.0), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A 10 mm cube from its own corner.
    fn cube_object(id: u32) -> String {
        let v: String = (0..8).map(|i| format!(r#"<vertex x="{}" y="{}" z="{}"/>"#, (i & 1) * 10, (i >> 1 & 1) * 10, (i >> 2) * 10)).collect();
        format!(r#"<object id="{id}" type="model"><mesh><vertices>{v}</vertices><triangles><triangle v1="0" v2="1" v3="7"/></triangles></mesh></object>"#)
    }

    /// Plate 1: objects 2 and 3, 2 mm apart. Plate 2: object 4 and a second copy of 3.
    fn cubes(path: &Path, more: &[(&str, &[u8])]) {
        let model = format!(
            r#"<model><resources>{}{}{}</resources><build><item objectid="2" transform="1 0 0 0 1 0 0 0 1 100 100 0"/><item objectid="3" transform="1 0 0 0 1 0 0 0 1 112 100 0"/><item objectid="4" transform="1 0 0 0 1 0 0 0 1 400 100 0"/><item objectid="3" transform="1 0 0 0 1 0 0 0 1 450 100 0"/></build></model>"#,
            cube_object(2), cube_object(3), cube_object(4)
        );
        let on = |o: u32, n: u32| format!(r#"<model_instance><metadata key="object_id" value="{o}"/><metadata key="instance_id" value="{n}"/></model_instance>"#);
        let settings = format!(
            r#"<config><plate><metadata key="plater_id" value="1"/>{}{}</plate><plate><metadata key="plater_id" value="2"/>{}{}</plate></config>"#,
            on(2, 0), on(3, 0), on(4, 0), on(3, 1)
        );
        let mut entries: Vec<(&str, &[u8])> = vec![("3D/3dmodel.model", model.as_bytes()), (super::MODEL_SETTINGS, settings.as_bytes())];
        entries.extend_from_slice(more);
        make_3mf(path, &entries);
    }

    #[test]
    fn scales_a_plate_about_its_middle() {
        let dir = std::env::temp_dir().join(format!("as-3mf-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (src, dest) = (dir.join("a.3mf"), dir.join("b.3mf"));
        cubes(&src, &[]);
        scale_plates(&src, &dest, &[1], 1.5).unwrap();
        let out = entry(&dest, "3D/3dmodel.model");
        // The footprint was x 100–122, y 100–110, so its middle is (111, 105); the 2 mm gap becomes 3.
        assert!(out.contains(r#"objectid="2" transform="1.5 0 0 0 1.5 0 0 0 1.5 94.5 97.5 0""#), "{out}");
        assert!(out.contains(r#"objectid="3" transform="1.5 0 0 0 1.5 0 0 0 1.5 112.5 97.5 0""#), "{out}");
        // The copy on plate 2 gets the size too, but stays there and didn't count for the middle. Object 4 is left alone.
        assert!(out.contains(r#"objectid="3" transform="1.5 0 0 0 1.5 0 0 0 1.5 450 100 0""#), "{out}");
        assert!(out.contains(r#"objectid="4" transform="1 0 0 0 1 0 0 0 1 400 100 0""#), "{out}");
        // Leaving an object out afterwards moves nothing.
        let left = dir.join("c.3mf");
        keep_plate_objects(&dest, &left, 1, &["2".into()]).unwrap();
        assert!(entry(&left, "3D/3dmodel.model").contains(r#"objectid="2" transform="1.5 0 0 0 1.5 0 0 0 1.5 94.5 97.5 0""#));
        // Single quotes are XML too; a plate that isn't there is refused, not printed at the old size.
        make_3mf(&src, &[("3D/3dmodel.model", b"<model><build><item objectid='2' transform='1 0 0 0 1 0 0 0 1 10 10 0'/></build></model>")]);
        scale_plates(&src, &dest, &[1], 2.0).unwrap();
        assert!(entry(&dest, "3D/3dmodel.model").contains(r#"transform="2 0 0 0 2 0 0 0 2 10 10 0""#));
        cubes(&src, &[]);
        assert!(scale_plates(&src, &dest, &[3], 2.0).is_err());
        make_3mf(&src, &[("3D/3dmodel.model", b"<model><build/></model>")]);
        assert!(scale_plates(&src, &dest, &[1], 2.0).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scales_a_plain_3mf() {
        let dir = std::env::temp_dir().join(format!("as-3mf-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (src, dest) = (dir.join("a.3mf"), dir.join("b.3mf"));
        // No plates, one item without a transform, one without a mesh.
        let model = format!(r#"<model><resources>{}</resources><build><item objectid="2"/><item objectid="9" transform="1 0 0 0 1 0 0 0 1 30 10 5"/></build></model>"#, cube_object(2));
        make_3mf(&src, &[("3D/3dmodel.model", model.as_bytes())]);
        scale_plates(&src, &dest, &[1], 2.0).unwrap();
        let out = entry(&dest, "3D/3dmodel.model");
        assert!(out.contains(r#"<item transform="2 0 0 0 2 0 0 0 2 -15 -5 0" objectid="2"/>"#), "{out}");
        assert!(out.contains(r#"objectid="9" transform="2 0 0 0 2 0 0 0 2 45 15 10""#), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scales_what_happens_at_a_height() {
        let dir = std::env::temp_dir().join(format!("as-3mf-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (src, dest, raised) = (dir.join("a.3mf"), dir.join("b.3mf"), dir.join("c.3mf"));
        let changes = br#"<custom_gcodes_per_layer><plate><plate_info id="1"/><layer top_z="5" type="1"/></plate><plate><plate_info id="2"/><layer top_z="5" type="1"/></plate></custom_gcodes_per_layer>"#;
        let ranges = br#"<objects><object id="1"><range min_z="1" max_z="4"><option opt_key="wall_loops">4</option></range></object><object id="3"><range min_z="1" max_z="4"/></object></objects>"#;
        cubes(&src, &[(super::CUSTOM_GCODE, changes), (LAYER_PROFILE, b"object_id=1|0;0.2;10;0.1\nobject_id=3|0;0.2;10;0.1\n"), (super::HEIGHT_RANGES, ranges)]);
        assert!(has_height_content(&src, &[1]));
        scale_plates(&src, &dest, &[1], 1.5).unwrap();
        // Objects are numbered by build item: 1 is object 2 (plate 1), 3 is object 4 (plate 2).
        assert_eq!(entry(&dest, LAYER_PROFILE), "object_id=1|0;0.2;15;0.1\nobject_id=3|0;0.2;10;0.1\n");
        let out = entry(&dest, super::HEIGHT_RANGES);
        assert!(out.contains(r#"<range min_z="1.5" max_z="6"><option opt_key="wall_loops">4<"#) && out.contains(r#"<range min_z="1" max_z="4"/>"#), "{out}");
        let out = entry(&dest, super::CUSTOM_GCODE);
        // 4.8 mm is printed before the layer ending at 5, so 7.2 mm at 150 %.
        assert!(out.contains(r#"id="1"/><layer top_z="7.4""#) && out.contains(r#"id="2"/><layer top_z="5""#), "{out}");
        let snapped = |plate, first, layer| {
            let done = snap_changes(&dest, &raised, plate, (0.2, 0.2), first, layer).unwrap();
            let top = change_heights(&entry(&raised, super::CUSTOM_GCODE), Some(&[plate]));
            format!("{:.2} {:.2}", done[0], top[0])
        };
        assert_eq!(snapped(1, 0.2, 0.2), "7.20 7.40");
        assert_eq!(snapped(2, 0.2, 0.2), "4.80 5.00");
        // Other layers: the nearest; a pocket halfway into a layer isn't closed first.
        assert_eq!(snapped(1, 0.2, 0.28), "7.20 7.48");
        assert_eq!(snapped(1, 0.1, 0.2), "7.10 7.30");
        assert_eq!(scaled_change(5.0, 0.2, 0.2, 0.5), 2.6);
        assert_eq!(scaled_change(0.2, 0.2, 0.2, 3.0), 0.2);
        assert!(!has_own_layers(&src));
        cubes(&src, &[(super::CUSTOM_GCODE, changes)]);
        assert!(has_height_content(&src, &[2]) && !has_height_content(&src, &[3]));
        cubes(&src, &[]);
        assert!(!has_height_content(&src, &[1]) && snap_changes(&src, &raised, 1, (0.2, 0.2), 0.2, 0.2).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn joins_overlapping_parts_of_a_plain_3mf() {
        let dir = std::env::temp_dir().join(format!("as-3mf-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("a.3mf");
        let cube = |id: u32, name: &str, o: f32| {
            let v: String = [[0., 0., 0.], [10., 0., 0.], [10., 10., 0.], [0., 10., 10.]].iter().map(|p: &[f32; 3]| format!(r#"<vertex x="{}" y="{}" z="{}"/>"#, p[0] + o, p[1] + o, p[2])).collect();
            format!(r#"<object id="{id}" type="model" name="{name}"><mesh><vertices>{v}</vertices><triangles><triangle v1="0" v2="1" v3="2"/><triangle v1="0" v2="2" v3="3"/></triangles></mesh></object>"#)
        };
        // Donut and icing overlap; the sprinkle stands 50 mm off.
        let model = format!(
            r#"<model><resources>{}{}{}</resources><build><item objectid="2"/><item objectid="3"/><item objectid="4" transform="1 0 0 0 1 0 0 0 1 50 0 0"/></build></model>"#,
            cube(2, "Donut", 0.0),
            cube(3, "Icing", 5.0),
            cube(4, "Sprinkle", 0.0)
        );
        make_3mf(&src, &[("3D/3dmodel.model", model.as_bytes())]);
        assert_eq!(prepare_plain(&src).unwrap(), (2, 0));
        let out = entry(&src, "3D/3dmodel.model");
        assert!(out.contains(r#"<object id="5" type="model" name="Donut">"#), "{out}");
        assert!(out.contains(r#"<component objectid="2"/>"#) && out.contains(r#"<component objectid="3"/>"#), "{out}");
        let objects = inspect(&src).unwrap().plates[0].objects.clone();
        assert!(inspect(&src).unwrap().filaments.is_empty());
        assert_eq!(objects.iter().map(|o| (o.id.as_str(), o.name.as_str())).collect::<Vec<_>>(), [("5", "Donut"), ("4", "Sprinkle")]);
        // Nothing overlaps any more.
        assert_eq!(prepare_plain(&src).unwrap(), (0, 0));
        // Centred on (128, 128): the layout spans x 0..60, y 0..15.
        let dest = dir.join("b.3mf");
        centre_layout(&src, &dest, (128.0, 128.0)).unwrap();
        let out = entry(&dest, "3D/3dmodel.model");
        assert!(out.contains(r#"<item transform="1 0 0 0 1 0 0 0 1 98.000000 120.500000 0" objectid="5"/>"#), "{out}");
        assert!(out.contains(r#"transform="1 0 0 0 1 0 0 0 1 148.000000 120.500000 0""#), "{out}");
        // Leaving an object out of a plain 3MF drops its build item.
        keep_plate_objects(&src, &dest, 1, &["4".into()]).unwrap();
        let out = entry(&dest, "3D/3dmodel.model");
        assert!(!out.contains(r#"<item objectid="5""#) && out.contains(r#"objectid="4""#), "{out}");
        // Colours of the parts (basematerials) become filament slots.
        let coloured = dir.join("c.3mf");
        let model = format!(
            r##"<model><resources><basematerials id="1"><base name="Dough" displaycolor="#D9A066FF"/><base name="Icing" displaycolor="#F27BB0"/></basematerials>{}{}{}</resources><build><item objectid="2"/><item objectid="3"/><item objectid="4" transform="1 0 0 0 1 0 0 0 1 50 0 0"/></build></model>"##,
            cube(2, "Donut", 0.0).replace(r#"name="Donut""#, r#"name="Donut" pid="1" pindex="0""#),
            cube(3, "Icing", 5.0).replace(r#"name="Icing""#, r#"name="Icing" pid="1" pindex="1""#),
            cube(4, "Sprinkle", 0.0).replace(r#"name="Sprinkle""#, r#"name="Sprinkle" pid="1" pindex="1""#)
        );
        make_3mf(&coloured, &[("3D/3dmodel.model", model.as_bytes())]);
        assert_eq!(prepare_plain(&coloured).unwrap(), (2, 2));
        let settings = entry(&coloured, super::MODEL_SETTINGS);
        assert!(settings.contains(r#"<part id="3" subtype="normal_part">"#) && settings.contains(r#"<metadata key="extruder" value="2"/>"#), "{settings}");
        let i = inspect(&coloured).unwrap();
        assert_eq!(i.filaments.iter().map(|f| f.color.as_str()).collect::<Vec<_>>(), ["#D9A066", "#F27BB0"]);
        assert_eq!(i.plates[0].objects.len(), 2);
        assert!(is_plain(&coloured));
        assert_eq!(prepare_plain(&coloured).unwrap(), (0, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merges_filaments() {
        let dir = std::env::temp_dir().join(format!("as-3mf-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (src, dest) = (dir.join("a.3mf"), dir.join("b.3mf"));
        let settings = r#"<object id="1"><metadata key="extruder" value="2"/><part id="1"><metadata key="extruder" value="3"/></part></object>"#;
        let layers = r##"<layer top_z="1" type="2" extruder="3" color="#111111"/>"##;
        let project = serde_json::json!({"flush_volumes_matrix": ["0","1","2", "3","0","4", "5","6","0"]});
        make_3mf(&src, &[
            ("Metadata/model_settings.config", settings.as_bytes()),
            ("Metadata/custom_gcode_per_layer.xml", layers.as_bytes()),
            ("Metadata/project_settings.config", project.to_string().as_bytes()),
        ]);
        merge_filaments(&src, &dest, &[1, 1, 3]).unwrap();
        let s = entry(&dest, super::MODEL_SETTINGS);
        assert!(s.contains(r#"<object id="1"><metadata key="extruder" value="1"/>"#) && s.contains(r#"<part id="1"><metadata key="extruder" value="3"/>"#));
        assert!(entry(&dest, CUSTOM_GCODE).contains(r#"extruder="3""#));
        let v: serde_json::Value = serde_json::from_str(&entry(&dest, PROJECT_SETTINGS)).unwrap();
        // Slots 1 and 2 are one now; 3 still purges from and to them.
        assert_eq!(v["flush_volumes_matrix"], serde_json::json!(["0","0","2", "0","0","4", "5","6","0"]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn single_plate_combines_plates_and_repeats_them() {
        let dir = std::env::temp_dir().join(format!("as-3mf-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (src, dest) = (dir.join("a.3mf"), dir.join("b.3mf"));
        two_plate_project(&src);
        single_plate(&src, &dest, &[2, 1], 2, 0).unwrap();
        let settings = entry(&dest, super::MODEL_SETTINGS);
        assert_eq!(settings.matches("<plate>").count(), 1);
        assert!(settings.contains(r#"key="plater_id" value="1""#) && !settings.contains(r#"key="plater_id" value="2""#));
        // Both plates' objects, twice each.
        assert_eq!(settings.matches("<model_instance>").count(), 4);
        assert_eq!(settings.matches(r#"assemble_item object_id="7" instance_id="1""#).count(), 1);
        assert_eq!(entry(&dest, "3D/3dmodel.model").matches("<item ").count(), 4);
        assert_eq!(plate_instance_counts(&dest), [4]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sets_the_filament_of_named_objects() {
        let dir = std::env::temp_dir().join(format!("as-3mf-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (src, dest) = (dir.join("a.3mf"), dir.join("b.3mf"));
        two_plate_project(&src);
        set_object_slots(&src, &dest, |n| n.starts_with("airslice-e0_").then_some(3)).unwrap();
        let settings = entry(&dest, super::MODEL_SETTINGS);
        assert!(settings.contains("value=\"airslice-e0_1.stl\"/>\n    <metadata key=\"extruder\" value=\"3\""));
        assert!(settings.contains("value=\"one\"/>\n    <metadata key=\"extruder\" value=\"1\""));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn numbers_a_plates_objects_by_build_order() {
        let dir = std::env::temp_dir().join(format!("as-3mf-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("a.3mf");
        two_plate_project(&src);
        assert_eq!(plate_object_numbers(&src, 1), Some(vec![2]));
        assert_eq!(plate_object_numbers(&src, 2), Some(vec![1]));
        assert_eq!(plate_object_numbers(&src, 3), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    pub fn make_3mf(path: &Path, entries: &[(&str, &[u8])]) {
        let f = std::fs::File::create(path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        for (name, data) in entries {
            z.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(data).unwrap();
        }
        z.finish().unwrap();
    }

    const MODEL_SETTINGS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<config>
  <object id="2"><metadata key="name" value="Benchy"/></object>
  <plate>
    <metadata key="plater_id" value="1"/>
    <metadata key="plater_name" value="Hull"/>
    <metadata key="thumbnail_file" value="Metadata/plate_1.png"/>
    <model_instance><metadata key="object_id" value="2"/></model_instance>
  </plate>
  <plate>
    <metadata key="plater_id" value="2"/>
    <metadata key="plater_name" value=""/>
    <model_instance><metadata key="object_id" value="3"/></model_instance>
    <model_instance><metadata key="object_id" value="4"/></model_instance>
  </plate>
  <plate><metadata key="plater_id" value="3"/></plate>
</config>"#;

    const SLICE_INFO: &str = r##"<?xml version="1.0" encoding="UTF-8"?>
<config>
  <header><header_item key="X-BBL-Client-Type" value="slicer"/></header>
  <plate>
    <metadata key="index" value="2"/>
    <metadata key="prediction" value="3045"/>
    <metadata key="weight" value="12.50"/>
    <object identify_id="1" name="a" skipped="false"/>
    <filament id="1" tray_info_idx="GFA00" type="PLA" color="#ffffff" used_m="3.98" used_g="11.86"/>
    <filament id="3" type="PETG" color="#00FF00FF" used_m="0.2" used_g="0.64"/>
  </plate>
</config>"##;

    #[test]
    fn inspects_project() {
        let dir = std::env::temp_dir().join(format!("as-3mf-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("model.3mf");
        let settings = br##"{"printer_model":"Bambu Lab A1","printer_settings_id":"Bambu Lab A1 0.4 nozzle","filament_type":["PLA","PETG"],"filament_colour":["#FF0000","#00ff00"]}"##;
        make_3mf(&p, &[
            ("Metadata/model_settings.config", MODEL_SETTINGS.as_bytes()),
            ("Metadata/project_settings.config", settings),
            ("Metadata/plate_1.png", b"png"),
        ]);
        let i = inspect(&p).unwrap();
        assert_eq!(i.kind, "project");
        assert_eq!(i.plates.len(), 2, "empty plate 3 is dropped");
        assert_eq!(i.plates[0].name.as_deref(), Some("Hull"));
        assert!(i.plates[0].has_thumbnail);
        assert_eq!(i.plates[1].object_count, 2);
        assert!(!i.plates[1].has_thumbnail);
        assert_eq!(i.printer_model.as_deref(), Some("Bambu Lab A1"));
        assert_eq!(i.filaments[1], FilamentInfo { kind: "PETG".into(), color: "#00FF00".into() });
        assert_eq!(thumbnail(&p, 1).unwrap(), b"png");
        assert!(thumbnail(&p, 2).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reads_slice_results() {
        let dir = std::env::temp_dir().join(format!("as-3mf-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("out.3mf");
        make_3mf(&p, &[
            ("Metadata/slice_info.config", SLICE_INFO.as_bytes()),
            ("Metadata/plate_2.gcode", b"G28"),
            ("Metadata/project_settings.config", br#"{"filament_type":["PLA","PLA","PETG","PLA"]}"#),
        ]);
        let (plates, slots) = slice_results(&p).unwrap();
        assert_eq!(slots, 4);
        assert_eq!(plates.len(), 1);
        let pl = &plates[0];
        assert_eq!(pl.index, 2);
        assert_eq!(pl.gcode_entry.as_deref(), Some("Metadata/plate_2.gcode"));
        assert_eq!(pl.prediction_secs, Some(3045));
        assert_eq!(pl.object_count, 1);
        assert_eq!(pl.filaments.len(), 2);
        assert_eq!(pl.filaments[0].color, "#FFFFFF");
        assert_eq!(pl.filaments[1].id, 3);
        assert_eq!(pl.filaments[1].color, "#00FF00");
        let i = inspect(&p).unwrap();
        assert_eq!(i.kind, "sliced");
        assert_eq!(i.plates.iter().map(|p| p.index).collect::<Vec<_>>(), vec![2]);
        assert_eq!((i.plates[0].prediction_secs, i.plates[0].weight_g), (Some(3045), Some(12.5)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn edits_project_settings() {
        // As printed by OrcaSlicer for a Bambu Studio 2.8 project.
        let out = "Param values in 3mf/config error: \n\
            raft_first_layer_expansion: -1 not in range [0,2147483647]\n\
            wall_filament: 0 not in range [1,2147483647]\n\
            run found error, return -18, exit...";
        let keys = rejected_settings(out);
        assert_eq!(keys, vec!["raft_first_layer_expansion", "wall_filament"]);

        let dir = std::env::temp_dir().join(format!("as-3mf-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (src, dest) = (dir.join("in.3mf"), dir.join("out.3mf"));
        let objects = "<config>\n  <object id=\"2\">\n    <metadata key=\"name\" value=\"Rex\"/>\n    <metadata key=\"wall_filament\" value=\"0\"/>\n  </object>\n</config>";
        make_3mf(&src, &[
            ("3D/3dmodel.model", b"<model/>"),
            ("Metadata/project_settings.config", br#"{"raft_first_layer_expansion":"-1","wall_filament":"0","layer_height":"0.2"}"#),
            ("Metadata/model_settings.config", objects.as_bytes()),
        ]);
        edit_settings(&src, &dest, &keys, &[("curr_bed_type".into(), "Textured PEI Plate".into())]).unwrap();
        let mut z = open(&dest).unwrap();
        let project: serde_json::Value = serde_json::from_str(&read_text(&mut z, "Metadata/project_settings.config").unwrap()).unwrap();
        assert_eq!(project, serde_json::json!({ "layer_height": "0.2", "curr_bed_type": "Textured PEI Plate" }));
        assert_eq!(project_setting(&dest, "curr_bed_type").as_deref(), Some("Textured PEI Plate"));
        assert_eq!(project_setting(&dest, "nope"), None);
        let objects = read_text(&mut z, "Metadata/model_settings.config").unwrap();
        assert!(objects.contains("value=\"Rex\"") && !objects.contains("wall_filament"));
        assert_eq!(read_text(&mut z, "3D/3dmodel.model").unwrap(), "<model/>");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn keeps_chosen_objects_on_a_plate() {
        let dir = std::env::temp_dir().join(format!("as-3mf-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (src, dest) = (dir.join("in.3mf"), dir.join("out.3mf"));
        make_3mf(&src, &[("Metadata/model_settings.config", MODEL_SETTINGS.as_bytes())]);
        let i = inspect(&src).unwrap();
        let ids: Vec<&str> = i.plates[1].objects.iter().map(|o| o.id.as_str()).collect();
        assert_eq!(ids, vec!["3", "4"]);
        assert_eq!(i.plates[0].objects[0].name, "Benchy");
        keep_plate_objects(&src, &dest, 2, &["4".to_string()]).unwrap();
        let after = inspect(&dest).unwrap();
        assert_eq!(after.plates[1].objects.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(), vec!["4"]);
        // Other plates are left alone.
        assert_eq!(after.plates[0].object_count, 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn mesh_is_one_plate() {
        let i = inspect(Path::new("/nope/part.stl")).unwrap();
        assert_eq!(i.kind, "mesh");
        assert_eq!(i.plates.len(), 1);
    }
}
