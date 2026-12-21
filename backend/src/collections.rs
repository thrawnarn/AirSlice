//! Private collections that live only in AirSlice: model pages (MakerWorld,
//! Printables, Thingiverse), links straight to a model file, and files kept
//! on this server (STL, 3MF, OBJ, STEP). The list is in state.json
//! (`Data::collections`), files in `$DATA_DIR/collections/<collection>/`.
//!
//! Files take disk space, so every file is checked against the free space
//! (`MIN_FREE` always stays free for slicing) and the total against the
//! warning limit in the storage settings (`collections_warn_mb`).

use crate::{
    jobs,
    models::{Job, Source, now},
    sources,
    state::Shared,
};
use anyhow::{anyhow, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Free space a collection file may never take: slicing writes big files.
pub const MIN_FREE: u64 = 1024 * 1024 * 1024;
/// Below this much free space (or a tenth of the disk) the app warns.
pub const LOW_FREE: u64 = 5 * 1024 * 1024 * 1024;
const MAX_COLLECTIONS: usize = 200;
const MAX_ITEMS: usize = 1000;
const THUMB_SIZE: usize = 360;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalCollection {
    pub id: String,
    pub title: String,
    pub created_at: i64,
    pub updated_at: i64,
    /// Newest first.
    #[serde(default)]
    pub items: Vec<CollectionItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionItem {
    pub id: String,
    pub added_at: i64,
    pub title: String,
    /// `makerworld`, `printables`, `thingiverse` (a model page), `link`
    /// (straight to a file) or `upload` (a file kept here).
    pub source: Source,
    /// The model page or file link; empty for a kept file.
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub cover: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    /// Kept file: the name it came with (its type is taken from it).
    #[serde(default)]
    pub file_name: Option<String>,
    /// Kept file: its name in the collection's folder.
    #[serde(default)]
    pub stored: Option<String>,
    #[serde(default)]
    pub size_bytes: u64,
    /// A picture is kept next to the file (`<id>.png`).
    #[serde(default)]
    pub has_thumbnail: bool,
}

impl CollectionItem {
    pub fn is_file(&self) -> bool {
        self.stored.is_some()
    }
}

/// Disk use of the collections and what the app should warn about.
#[derive(Debug, Clone, Serialize)]
pub struct Space {
    /// Bytes the collections' files take.
    pub used_bytes: u64,
    pub free_bytes: u64,
    pub total_bytes: u64,
    /// Largest file that can be kept now (free space minus `MIN_FREE`, at most the download cap).
    pub max_file_bytes: u64,
    /// Warning limit for the collections' files (0 = none).
    pub limit_bytes: u64,
    pub over_limit: bool,
    pub low_disk: bool,
}

pub fn root(state: &Shared) -> PathBuf {
    state.cfg.data_dir.join("collections")
}

fn dir(state: &Shared, id: &str) -> PathBuf {
    root(state).join(id)
}

/// Free and total bytes of the file system holding `path`.
pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid C string and `st` a properly sized out-parameter.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let block = st.f_frsize as u64;
    Some((st.f_bavail as u64 * block, st.f_blocks as u64 * block))
}

pub fn space_from(used: u64, free: u64, total: u64, limit_mb: u32) -> Space {
    let limit_bytes = limit_mb as u64 * 1024 * 1024;
    Space {
        used_bytes: used,
        free_bytes: free,
        total_bytes: total,
        max_file_bytes: free.saturating_sub(MIN_FREE).min(sources::MAX_DOWNLOAD),
        limit_bytes,
        over_limit: limit_bytes > 0 && used > limit_bytes,
        low_disk: total > 0 && (free < LOW_FREE || free < total / 10),
    }
}

pub async fn space(state: &Shared) -> Space {
    let limit = state.store.read(|d| d.storage.collections_warn_mb).await;
    let used: u64 = state.store.read(|d| d.collections.iter().flat_map(|c| &c.items).map(|i| i.size_bytes).sum()).await;
    let data = state.cfg.data_dir.clone();
    let (free, total) = tokio::task::spawn_blocking(move || disk_space(&data)).await.ok().flatten().unwrap_or((0, 0));
    space_from(used, free, total, limit)
}

pub async fn list(state: &Shared) -> Vec<LocalCollection> {
    state.store.read(|d| d.collections.clone()).await
}

pub async fn get(state: &Shared, id: &str) -> anyhow::Result<LocalCollection> {
    state.store.read(|d| d.collections.iter().find(|c| c.id == id).cloned()).await.ok_or_else(|| anyhow!("collection not found"))
}

fn clean_title(title: &str) -> anyhow::Result<String> {
    let t = title.trim();
    if t.is_empty() {
        bail!("give the collection a name");
    }
    Ok(t.chars().take(120).collect())
}

fn new_id(len: usize) -> String {
    uuid::Uuid::new_v4().simple().to_string()[..len].to_string()
}

pub async fn create(state: &Shared, title: &str) -> anyhow::Result<LocalCollection> {
    let title = clean_title(title)?;
    let t = now();
    let c = LocalCollection { id: new_id(10), title, created_at: t, updated_at: t, items: vec![] };
    let added = c.clone();
    state
        .store
        .update(move |d| {
            if d.collections.len() >= MAX_COLLECTIONS {
                bail!("AirSlice keeps at most {MAX_COLLECTIONS} collections");
            }
            d.collections.insert(0, added);
            Ok(())
        })
        .await??;
    Ok(c)
}

pub async fn rename(state: &Shared, id: &str, title: &str) -> anyhow::Result<LocalCollection> {
    let title = clean_title(title)?;
    let id = id.to_string();
    state
        .store
        .update(move |d| {
            let c = d.collections.iter_mut().find(|c| c.id == id).ok_or_else(|| anyhow!("collection not found"))?;
            c.title = title;
            c.updated_at = now();
            Ok(c.clone())
        })
        .await?
}

/// Remove a collection and its kept files.
pub async fn delete(state: &Shared, id: &str) -> anyhow::Result<()> {
    let key = id.to_string();
    let found = state
        .store
        .update(move |d| {
            let before = d.collections.len();
            d.collections.retain(|c| c.id != key);
            before != d.collections.len()
        })
        .await?;
    if !found {
        bail!("collection not found");
    }
    let _ = tokio::fs::remove_dir_all(dir(state, id)).await;
    Ok(())
}

async fn push_item(state: &Shared, id: &str, item: CollectionItem) -> anyhow::Result<CollectionItem> {
    let key = id.to_string();
    let added = item.clone();
    state
        .store
        .update(move |d| {
            let c = d.collections.iter_mut().find(|c| c.id == key).ok_or_else(|| anyhow!("collection not found"))?;
            if !added.url.is_empty() && c.items.iter().any(|i| same_link(i, &added)) {
                bail!("That link is already in this collection.");
            }
            c.items.insert(0, added);
            c.updated_at = now();
            Ok::<_, anyhow::Error>(())
        })
        .await??;
    Ok(item)
}

async fn check_room(state: &Shared, id: &str) -> anyhow::Result<()> {
    let c = get(state, id).await?;
    if c.items.len() >= MAX_ITEMS {
        bail!("A collection holds at most {MAX_ITEMS} models. Make another collection.");
    }
    Ok(())
}

/// Save a link: a model page is looked up for its name and picture; a link
/// to a file is kept as a link (nothing is downloaded until it's printed).
pub async fn add_link(state: &Shared, id: &str, url: &str) -> anyhow::Result<CollectionItem> {
    check_room(state, id).await?;
    let url = url.trim();
    if url.is_empty() {
        bail!("paste a link");
    }
    let parsed = sources::parse_link(url)?;
    let item = match jobs::resolve(state, url).await {
        Ok(m) => CollectionItem {
            id: new_id(8),
            added_at: now(),
            title: m.title,
            source: m.source,
            url: m.url,
            cover: m.cover,
            author: m.author,
            file_name: None,
            stored: None,
            size_bytes: 0,
            has_thumbnail: false,
        },
        // A site that's down or wants a sign-in now shouldn't stop saving the link.
        Err(e) if parsed.source != Source::Link => {
            tracing::info!("saving a link without looking it up: {e:#}");
            CollectionItem {
                id: new_id(8),
                added_at: now(),
                title: link_title(&parsed.url),
                source: parsed.source,
                url: parsed.url,
                cover: None,
                author: None,
                file_name: None,
                stored: None,
                size_bytes: 0,
                has_thumbnail: false,
            }
        }
        Err(e) => return Err(e),
    };
    push_item(state, id, item).await
}

/// What importing a MakerWorld collection did.
#[derive(Debug, Clone, Serialize)]
pub struct Imported {
    /// The MakerWorld collection's name.
    pub title: String,
    pub added: usize,
    /// Already in the collection.
    pub skipped: usize,
    /// Models left out because the collection was full.
    pub left_out: usize,
}

/// The model a page link leads to: site and model id, however the link is
/// written (`/en/models/1-name`, `/models/1#profileId-2`). `None` for file links.
fn model_key(url: &str) -> Option<(Source, bool, String)> {
    let l = sources::parse_link(url).ok()?;
    (!l.model_id.is_empty()).then_some((l.source, l.china, l.model_id))
}

/// Two items for the same model page, or the same file link.
fn same_link(a: &CollectionItem, b: &CollectionItem) -> bool {
    a.url == b.url || (a.source == b.source && model_key(&a.url).is_some_and(|k| Some(k) == model_key(&b.url)))
}

/// Save every model of a MakerWorld collection (a link to it) as a model link.
/// Public collections work without a linked Bambu account.
pub async fn import_makerworld(state: &Shared, id: &str, url: &str) -> anyhow::Result<Imported> {
    let (mw, china) = sources::makerworld::collection_link(url).ok_or_else(|| anyhow!("that's not a link to a MakerWorld collection"))?;
    let c = get(state, id).await?;
    let token = state.store.read(|d| d.bambu.token_for(china)).await;
    let (title, _) = sources::makerworld::collection_info(&state.http, china, token.as_deref(), &mw).await?;
    let mut have: std::collections::HashSet<_> = c.items.iter().filter_map(|i| model_key(&i.url)).collect();
    let room = MAX_ITEMS.saturating_sub(c.items.len());
    let (mut new, mut skipped, mut left_out) = (Vec::new(), 0, 0);
    let mut offset = 0u32;
    loop {
        let page = sources::makerworld::collection_models(&state.http, china, token.as_deref(), &mw, offset, 50).await?;
        let n = page.models.len() as u32;
        for m in page.models {
            if !have.insert((Source::Makerworld, china, m.id.clone())) {
                skipped += 1;
            } else if new.len() >= room {
                left_out += 1;
            } else {
                new.push(CollectionItem {
                    id: new_id(8),
                    added_at: now(),
                    title: m.title,
                    source: Source::Makerworld,
                    url: m.url,
                    cover: m.cover,
                    author: m.author,
                    file_name: None,
                    stored: None,
                    size_bytes: 0,
                    has_thumbnail: false,
                });
            }
        }
        offset += 50;
        // A short page ends it, even when `total` counts hidden models.
        if n < 50 || offset as u64 >= page.total || offset >= 5000 {
            break;
        }
    }
    let added = new.len();
    if added > 0 {
        let key = id.to_string();
        state
            .store
            .update(move |d| {
                let c = d.collections.iter_mut().find(|c| c.id == key).ok_or_else(|| anyhow!("collection not found"))?;
                // The collection's own order, first model on top.
                for item in new.into_iter().rev() {
                    c.items.insert(0, item);
                }
                c.updated_at = now();
                Ok::<_, anyhow::Error>(())
            })
            .await??;
    }
    Ok(Imported { title, added, skipped, left_out })
}

/// A new AirSlice collection named after a MakerWorld collection, with its models.
pub async fn create_from_makerworld(state: &Shared, url: &str) -> anyhow::Result<(LocalCollection, Imported)> {
    let (mw, china) = sources::makerworld::collection_link(url).ok_or_else(|| anyhow!("that's not a link to a MakerWorld collection"))?;
    let token = state.store.read(|d| d.bambu.token_for(china)).await;
    let (title, _) = sources::makerworld::collection_info(&state.http, china, token.as_deref(), &mw).await?;
    let c = create(state, &title).await?;
    match import_makerworld(state, &c.id, url).await {
        Ok(i) => Ok((get(state, &c.id).await?, i)),
        Err(e) => {
            let _ = delete(state, &c.id).await;
            Err(e)
        }
    }
}

/// A readable name for a link that couldn't be looked up.
fn link_title(url: &str) -> String {
    let Ok(u) = url::Url::parse(url) else { return url.to_string() };
    let last = u.path_segments().and_then(|mut s| s.rfind(|p| !p.is_empty()).map(|p| p.to_string()));
    match last {
        Some(p) => {
            let words = p.trim_start_matches(|c: char| c.is_ascii_digit() || c == '-').replace(['-', '_'], " ");
            if words.trim().is_empty() { u.host_str().unwrap_or(url).to_string() } else { words.trim().to_string() }
        }
        None => u.host_str().unwrap_or(url).to_string(),
    }
}

/// Keep an uploaded file. `expected` is the request's size when known, so a
/// file that can't fit is refused before anything is written.
pub async fn add_upload<S, E>(state: &Shared, id: &str, file_name: &str, expected: Option<u64>, mut chunks: S) -> anyhow::Result<CollectionItem>
where
    S: futures::Stream<Item = Result<bytes::Bytes, E>> + Unpin,
    E: std::fmt::Display,
{
    use futures::StreamExt;
    use tokio::io::AsyncWriteExt;
    check_room(state, id).await?;
    let (title, _) = sources::model_file(file_name)?;
    let room = space(state).await;
    if let Some(len) = expected
        && len > room.max_file_bytes
    {
        bail!("{}", no_room(len, &room));
    }
    let item_id = new_id(8);
    let stored = format!("{item_id}.{}", sources::extension(file_name));
    let folder = dir(state, id);
    tokio::fs::create_dir_all(&folder).await?;
    let path = folder.join(&stored);
    let mut out = tokio::fs::File::create(&path).await?;
    let mut size = 0u64;
    let result: anyhow::Result<()> = async {
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk.map_err(|e| anyhow!("upload interrupted: {e}"))?;
            size += chunk.len() as u64;
            if size > room.max_file_bytes {
                bail!("{}", no_room(size, &room));
            }
            out.write_all(&chunk).await?;
        }
        out.flush().await?;
        Ok(())
    }
    .await;
    drop(out);
    if let Err(e) = result {
        let _ = tokio::fs::remove_file(&path).await;
        return Err(e);
    }
    keep_file(state, id, item_id, title, file_name, stored, size, None).await
}

fn no_room(size: u64, room: &Space) -> String {
    if room.max_file_bytes >= sources::MAX_DOWNLOAD {
        return format!("The file is too large: AirSlice keeps files up to {} MB.", sources::MAX_DOWNLOAD / 1_048_576);
    }
    format!(
        "Not enough disk space: the file is {} and only {} is free (AirSlice keeps {} free for slicing). Remove files from collections or old jobs under Settings → Storage.",
        mb(size),
        mb(room.free_bytes),
        mb(MIN_FREE)
    )
}

fn mb(b: u64) -> String {
    if b >= 1024 * 1024 * 1024 { format!("{:.1} GB", b as f64 / 1_073_741_824.0) } else { format!("{} MB", b.div_ceil(1_048_576)) }
}

/// Read the kept file, make its picture and add it to the collection. The
/// file is removed again when it can't be read.
#[allow(clippy::too_many_arguments)]
async fn keep_file(
    state: &Shared,
    id: &str,
    item_id: String,
    title: String,
    file_name: &str,
    stored: String,
    size: u64,
    cover: Option<String>,
) -> anyhow::Result<CollectionItem> {
    let path = dir(state, id).join(&stored);
    let thumb = dir(state, id).join(format!("{item_id}.png"));
    let (p, t) = (path.clone(), thumb.clone());
    let picture = tokio::task::spawn_blocking(move || -> anyhow::Result<bool> {
        crate::threemf::inspect(&p).map_err(|e| e.context("That file can't be read"))?;
        Ok(match make_thumbnail(&p) {
            Some(png) => std::fs::write(&t, png).is_ok(),
            None => false,
        })
    })
    .await?;
    let has_thumbnail = match picture {
        Ok(h) => h,
        Err(e) => {
            let _ = tokio::fs::remove_file(&path).await;
            return Err(e);
        }
    };
    let item = CollectionItem {
        id: item_id,
        added_at: now(),
        title,
        source: Source::Upload,
        url: String::new(),
        cover,
        author: None,
        file_name: Some(file_name.to_string()),
        stored: Some(stored),
        size_bytes: size,
        has_thumbnail,
    };
    match push_item(state, id, item).await {
        Ok(i) => Ok(i),
        Err(e) => {
            let _ = tokio::fs::remove_file(&path).await;
            let _ = tokio::fs::remove_file(&thumb).await;
            Err(e)
        }
    }
}

/// The 3MF's own plate picture, or a drawing of a mesh.
fn make_thumbnail(path: &Path) -> Option<Vec<u8>> {
    let name = path.to_string_lossy().to_lowercase();
    if name.ends_with(".3mf") {
        return crate::threemf::thumbnail(path, 1).ok();
    }
    let (positions, indices) = crate::preview::mesh_triangles(path).ok()?;
    match crate::thumb::render_png(&positions, &indices, THUMB_SIZE) {
        Ok(png) => Some(png),
        Err(e) => {
            tracing::info!("no picture for {}: {e:#}", path.display());
            None
        }
    }
}

/// Save a job's model: its file when it was uploaded, else its link.
pub async fn add_from_job(state: &Shared, id: &str, job_id: &str) -> anyhow::Result<CollectionItem> {
    check_room(state, id).await?;
    let job = jobs::get_job(state, job_id).await.ok_or_else(|| anyhow!("that job is gone"))?;
    match job.source {
        Source::External => bail!("This print wasn't started from AirSlice, so AirSlice has no file for it."),
        Source::Upload => {}
        _ if !job.model_url.is_empty() => return add_link(state, id, &job.model_url).await,
        _ => bail!("that job has no link to save"),
    }
    let input = job.input_file.as_ref().filter(|_| !job.files_removed).map(|f| jobs::job_dir(state, job_id).join(f));
    let Some(src) = input.filter(|p| p.exists()) else {
        bail!("The file of “{}” is gone. Upload it to the collection instead.", job.model_title);
    };
    let size = tokio::fs::metadata(&src).await?.len();
    let room = space(state).await;
    if size > room.max_file_bytes {
        bail!("{}", no_room(size, &room));
    }
    // The job's own copy may be a plain 3MF AirSlice already joined; that's still the model.
    let file_name = job.file.name.clone();
    let item_id = new_id(8);
    let stored = format!("{item_id}.{}", sources::extension(&file_name));
    let folder = dir(state, id);
    tokio::fs::create_dir_all(&folder).await?;
    let kept = folder.join(&stored);
    if let Err(e) = tokio::fs::copy(&src, &kept).await {
        // Half a file would take room without showing anywhere.
        let _ = tokio::fs::remove_file(&kept).await;
        return Err(anyhow!(e).context("copying the file"));
    }
    keep_file(state, id, item_id, job.model_title.clone(), &file_name, stored, size, None).await
}

pub async fn remove_item(state: &Shared, id: &str, item_id: &str) -> anyhow::Result<()> {
    let (key, iid) = (id.to_string(), item_id.to_string());
    let item = state
        .store
        .update(move |d| {
            let c = d.collections.iter_mut().find(|c| c.id == key)?;
            let pos = c.items.iter().position(|i| i.id == iid)?;
            c.updated_at = now();
            Some(c.items.remove(pos))
        })
        .await?
        .ok_or_else(|| anyhow!("that model isn't in this collection"))?;
    if let Some(stored) = &item.stored {
        let _ = tokio::fs::remove_file(dir(state, id).join(stored)).await;
    }
    let _ = tokio::fs::remove_file(dir(state, id).join(format!("{}.png", item.id))).await;
    Ok(())
}

pub async fn item(state: &Shared, id: &str, item_id: &str) -> anyhow::Result<CollectionItem> {
    get(state, id).await?.items.into_iter().find(|i| i.id == item_id).ok_or_else(|| anyhow!("that model isn't in this collection"))
}

pub async fn file_path(state: &Shared, id: &str, item: &CollectionItem) -> anyhow::Result<PathBuf> {
    let stored = item.stored.as_ref().ok_or_else(|| anyhow!("that's a link, not a kept file"))?;
    let p = dir(state, id).join(stored);
    if !tokio::fs::try_exists(&p).await.unwrap_or(false) {
        bail!("The file of “{}” is gone from the server. Remove it and upload it again.", item.title);
    }
    Ok(p)
}

pub async fn thumbnail(state: &Shared, id: &str, item_id: &str) -> anyhow::Result<Vec<u8>> {
    let it = item(state, id, item_id).await?;
    if !it.has_thumbnail {
        bail!("no picture");
    }
    Ok(tokio::fs::read(dir(state, id).join(format!("{}.png", it.id))).await?)
}

/// A job from an item: a kept file is copied, a file link downloaded. Model
/// pages are opened in the app instead (the person picks a profile there).
pub async fn start_job(state: &Shared, id: &str, item_id: &str) -> anyhow::Result<Job> {
    let it = item(state, id, item_id).await?;
    if it.is_file() {
        let path = file_path(state, id, &it).await?;
        let name = it.file_name.clone().unwrap_or_else(|| format!("{}.3mf", it.title));
        return jobs::create_from_file(state, &it.title, &name, &path, Some(format!("{id}/{}", it.id))).await;
    }
    if it.source == Source::Link {
        return jobs::create_from_file_link(state, &it.url).await;
    }
    bail!("that's a model page: open it to choose a file")
}

/// Put an item on a job's plate.
pub async fn add_to_plate(state: &Shared, job_id: &str, id: &str, item_id: &str) -> anyhow::Result<Job> {
    let it = item(state, id, item_id).await?;
    if it.is_file() {
        let path = file_path(state, id, &it).await?;
        let name = it.file_name.clone().unwrap_or_else(|| format!("{}.3mf", it.title));
        return jobs::add_extra_from_file(state, job_id, &it.title, &name, &path, format!("{id}/{}", it.id)).await;
    }
    jobs::add_extra(state, job_id, &it.url, None).await
}

/// How often an item was printed (finished prints), when last, and whether
/// it's printing now.
#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq)]
pub struct Printed {
    pub count: u32,
    pub last: Option<i64>,
    pub printing: bool,
}

/// Does this job print this item? Model pages by site and model id, file
/// links by link, kept files by the collection's mark (or, for prints from
/// before it was kept, the same uploaded file name). Models added to the
/// job's plate count too, when they were part of the slice.
fn job_matches(collection: &str, item: &CollectionItem, model_id: Option<&str>, job: &Job) -> bool {
    own_model_matches(collection, item, model_id, job) || job.extras.iter().any(|e| {
        let sliced = job.slice.as_ref().is_some_and(|s| s.files.iter().any(|f| f.id.as_deref() == Some(e.id.as_str())));
        sliced
            && if item.is_file() {
                e.collection_item.as_deref() == Some(format!("{collection}/{}", item.id).as_str())
            } else if e.source != item.source {
                false
            } else if item.source == Source::Link {
                e.model_url == item.url
            } else {
                model_id.is_some() && sources::parse_link(&e.model_url).ok().map(|l| l.model_id).as_deref() == model_id
            }
    })
}

fn own_model_matches(collection: &str, item: &CollectionItem, model_id: Option<&str>, job: &Job) -> bool {
    if item.is_file() {
        return job.collection_item.as_deref() == Some(format!("{collection}/{}", item.id).as_str())
            || (job.source == Source::Upload && job.collection_item.is_none() && item.file_name.as_deref() == Some(job.file.name.as_str()));
    }
    if item.source == Source::Link {
        return job.source == Source::Link && job.model_url == item.url;
    }
    job.source == item.source && !job.model_id.is_empty() && model_id == Some(job.model_id.as_str())
}

pub fn printed(collection: &str, item: &CollectionItem, jobs: &[Job]) -> Printed {
    let mut p = Printed::default();
    let model_id = if item.is_file() || item.source == Source::Link { None } else { sources::parse_link(&item.url).ok().map(|l| l.model_id) };
    for j in jobs.iter().filter(|j| job_matches(collection, item, model_id.as_deref(), j)) {
        match (&j.print, j.state) {
            (_, crate::models::JobState::Started) => p.printing = true,
            (Some(start), _) if start.outcome == Some(crate::models::PrintOutcome::Finished) => {
                p.count += 1;
                let at = start.ended_at.unwrap_or(start.started_at);
                p.last = Some(p.last.map_or(at, |l: i64| l.max(at)));
            }
            _ => {}
        }
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn space_warnings() {
        let gb = 1024 * 1024 * 1024u64;
        let s = space_from(3 * gb, 40 * gb, 50 * gb, 2048);
        assert!(s.over_limit);
        assert!(!s.low_disk);
        assert_eq!(s.max_file_bytes, sources::MAX_DOWNLOAD);
        let s = space_from(0, 2 * gb, 50 * gb, 0);
        assert!(!s.over_limit);
        assert!(s.low_disk);
        assert_eq!(s.max_file_bytes, sources::MAX_DOWNLOAD);
        let s = space_from(0, gb + 100, 50 * gb, 0);
        assert_eq!(s.max_file_bytes, 100);
        assert!(no_room(500 * 1024 * 1024, &s).starts_with("Not enough disk space"));
        let s = space_from(0, 0, 0, 0);
        assert_eq!(s.max_file_bytes, 0);
    }

    fn item(source: Source, url: &str, file: Option<&str>) -> CollectionItem {
        CollectionItem {
            id: "i1".into(),
            added_at: 0,
            title: "x".into(),
            source,
            url: url.into(),
            cover: None,
            author: None,
            file_name: file.map(str::to_string),
            stored: file.map(|_| "i1.stl".to_string()),
            size_bytes: 0,
            has_thumbnail: false,
        }
    }

    fn job(source: Source, url: &str, model_id: &str, file: &str, outcome: Option<crate::models::PrintOutcome>, ended: i64) -> Job {
        let (_, f) = sources::model_file(file).unwrap();
        let mut j = jobs::new_job(source, url.into(), model_id.into(), "x".into(), None, f);
        j.state = crate::models::JobState::Finished;
        j.print = outcome.map(|o| {
            let mut p: crate::models::PrintStart = serde_json::from_value(serde_json::json!({"printer_id": "p", "remote_file": "r", "ams_mapping": [], "use_ams": false, "started_at": 1})).unwrap();
            p.outcome = Some(o);
            p.ended_at = Some(ended);
            p
        });
        j
    }

    #[test]
    fn printed_models() {
        use crate::models::PrintOutcome::*;
        let page = item(Source::Makerworld, "https://makerworld.com/models/700000", None);
        let jobs = vec![
            job(Source::Makerworld, "https://makerworld.com/en/models/700000", "700000", "a.3mf", Some(Finished), 50),
            job(Source::Makerworld, "https://makerworld.com/en/models/700000", "700000", "a.3mf", Some(Finished), 90),
            job(Source::Makerworld, "https://makerworld.com/en/models/700000", "700000", "a.3mf", Some(Failed), 99),
            job(Source::Makerworld, "https://makerworld.com/en/models/1", "1", "a.3mf", Some(Finished), 99),
        ];
        assert_eq!(printed("c", &page, &jobs), Printed { count: 2, last: Some(90), printing: false });

        let file = item(Source::Upload, "", Some("cube.stl"));
        let mut mine = job(Source::Upload, "", "", "cube.stl", Some(Finished), 10);
        mine.collection_item = Some("c/i1".into());
        let mut other = job(Source::Upload, "", "", "cube.stl", Some(Finished), 20);
        other.collection_item = Some("d/i9".into());
        let old = job(Source::Upload, "", "", "cube.stl", Some(Finished), 30);
        let mut now = job(Source::Upload, "", "", "cube.stl", None, 0);
        now.state = crate::models::JobState::Started;
        now.collection_item = Some("c/i1".into());
        assert_eq!(printed("c", &file, &[mine, other, old, now]), Printed { count: 2, last: Some(30), printing: true });
    }

    #[test]
    fn models_added_to_a_plate_count_as_printed() {
        use crate::models::PrintOutcome::Finished;
        let mut j = job(Source::Makerworld, "https://makerworld.com/en/models/1", "1", "a.3mf", Some(Finished), 50);
        j.extras = serde_json::from_value(serde_json::json!([
            {"id": "e1", "title": "page", "source": "makerworld", "model_url": "https://makerworld.com/en/models/700000", "cover": null, "input_file": "e1.3mf", "kind": "project"},
            {"id": "e2", "title": "kept", "source": "upload", "cover": null, "input_file": "e2.stl", "kind": "mesh", "collection_item": "c/i1"},
            {"id": "e3", "title": "not on this slice", "source": "link", "model_url": "https://nas/a.stl", "cover": null, "input_file": "e3.stl", "kind": "mesh"},
        ]))
        .unwrap();
        let page = item(Source::Makerworld, "https://makerworld.com/models/700000", None);
        let kept = item(Source::Upload, "", Some("cube.stl"));
        let link = item(Source::Link, "https://nas/a.stl", None);
        let jobs = |j: &Job| [j.clone()];
        assert_eq!(printed("c", &page, &jobs(&j)).count, 0, "not sliced with it");
        j.slice = Some(
            serde_json::from_value(serde_json::json!({
                "plate": 1, "printer_id": "p", "settings": "project", "gcode_entry": "", "output_path": "", "filaments": [], "filament_slots": 1,
                "files": [{"title": "x", "slots": [1], "copies": 1}, {"id": "e1", "title": "page", "slots": [1], "copies": 1}, {"id": "e2", "title": "kept", "slots": [1], "copies": 2}],
            }))
            .unwrap(),
        );
        assert_eq!(printed("c", &page, &jobs(&j)).count, 1);
        assert_eq!(printed("c", &kept, &jobs(&j)).count, 1);
        assert_eq!(printed("d", &kept, &jobs(&j)).count, 0, "another collection's file");
        assert_eq!(printed("c", &link, &jobs(&j)).count, 0);
    }

    #[test]
    fn same_makerworld_model() {
        let same = |a: (Source, &str), b: (Source, &str)| same_link(&item(a.0, a.1, None), &item(b.0, b.1, None));
        let mw = |u| (Source::Makerworld, u);
        assert!(same(mw("https://makerworld.com/models/700000"), mw("https://makerworld.com/en/models/700000-acorn#profileId-1")));
        assert!(same(mw("https://makerworld.com/en/models/700000"), mw("https://makerworld.com/models/700000")));
        assert!(!same(mw("https://makerworld.com/models/700000"), mw("https://makerworld.com/models/70000")));
        assert!(!same(mw("https://makerworld.com/models/700000"), mw("https://makerworld.com.cn/models/700000")));
        assert!(!same(mw("https://makerworld.com/models/1"), (Source::Printables, "https://www.printables.com/model/1")));
        let link = |u| (Source::Link, u);
        assert!(!same(link("https://nas/a.stl"), link("https://nas/b.stl")));
        assert!(same(link("https://nas/a.stl"), link("https://nas/a.stl")));
    }

    #[test]
    fn titles_for_links_not_looked_up() {
        assert_eq!(link_title("https://makerworld.com/en/models/123456-cable-clip"), "cable clip");
        assert_eq!(link_title("https://www.printables.com/model/99-desk-hook"), "desk hook");
        assert_eq!(link_title("https://example.com/"), "example.com");
    }
}
