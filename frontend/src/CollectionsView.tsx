import { useEffect, useRef, useState, type FormEvent } from "react";
import { api } from "./api";
import { Notice, Sheet, fmtSize, remoteImg, toast } from "./ui";
import { locale, tr } from "./i18n";
import type { Job } from "./types";

interface Collection {
  id: string;
  title: string;
  count: number | null;
  covers: string[];
  kind: "mine" | "liked" | "downloads";
  owner: string | null;
}

interface CollectionModel {
  id: string;
  title: string;
  cover: string | null;
  author: string | null;
  url: string;
  prints: number | null;
}

const PAGE = 24;

// ------------------------------------------------------------------ AirSlice's own collections

export interface Space {
  used_bytes: number;
  free_bytes: number;
  total_bytes: number;
  max_file_bytes: number;
  limit_bytes: number;
  over_limit: boolean;
  low_disk: boolean;
}

interface LocalSummary {
  id: string;
  title: string;
  count: number;
  covers: string[];
  bytes: number;
  updated_at: number;
  printed: number;
}

interface LocalItem {
  id: string;
  title: string;
  source: string;
  url: string;
  author: string | null;
  file_name: string | null;
  size_bytes: number;
  picture: string | null;
  kind: "page" | "file" | "link";
  printed: { count: number; last: number | null; printing: boolean };
}

interface LocalCollection {
  id: string;
  title: string;
  items: LocalItem[];
  bytes: number;
  space: Space;
}

const MODEL_EXTS = ["3mf", "stl", "obj", "step", "stp"];

/** The collection of a MakerWorld link (makerworld.com/en/collections/123-name)
 * as `#/explore/c/` takes it: its id and site, "123.com" or "123.cn". */
export function makerworldCollection(text: string | null | undefined): string | null {
  const m = text?.match(/makerworld\.com(\.cn)?\/(?:[a-z]{2}(?:-[a-z]{2})?\/)?collections\/(\d+)/i);
  return m ? `${m[2]}${m[1] ? ".cn" : ".com"}` : null;
}

interface Imported {
  title: string;
  added: number;
  skipped: number;
  left_out: number;
}

/** "Added 12 models from “Board games” (3 were already here)". */
function importedText(i: Imported): string {
  const parts = [
    i.added === 1 ? tr("Added 1 model from “{0}”", [i.title]) : tr("Added {0} models from “{1}”", [i.added, i.title]),
    i.skipped ? tr("{0} already here", [i.skipped]) : null,
    i.left_out ? tr("{0} left out: the collection is full", [i.left_out]) : null,
  ];
  return parts.filter(Boolean).join(" · ");
}

/** What to say about the disk, or null when all is well. */
export function spaceWarning(s: Space): string | null {
  if (s.low_disk) return tr("The disk is nearly full: {0} free. Remove files you don't need from collections or old jobs.", [fmtSize(s.free_bytes)]);
  if (s.over_limit) return tr("Files in collections use {0}, more than the {1} you set under Settings → Storage.", [fmtSize(s.used_bytes), fmtSize(s.limit_bytes)]);
  return null;
}

/** Ask before a file that takes too much room; false = don't upload. */
function roomFor(files: File[], s: Space): boolean {
  const big = files.find((f) => f.size > s.max_file_bytes);
  if (big) {
    toast(
      s.max_file_bytes >= 512 * 1024 * 1024
        ? tr("{0} is too large: AirSlice keeps files up to 512 MB.", [big.name])
        : tr("Not enough disk space for {0} ({1}). Only {2} is free.", [big.name, fmtSize(big.size), fmtSize(s.free_bytes)]),
    );
    return false;
  }
  const total = files.reduce((n, f) => n + f.size, 0);
  const after = s.used_bytes + total;
  const freeAfter = s.free_bytes - total;
  if (s.limit_bytes > 0 && after > s.limit_bytes) {
    return confirm(tr("Files in collections will use {0}, more than your limit of {1}. Keep {2} anyway?", [fmtSize(after), fmtSize(s.limit_bytes), fmtSize(total)]));
  }
  if (s.total_bytes > 0 && (freeAfter < 5 * 1024 ** 3 || freeAfter < s.total_bytes / 10)) {
    return confirm(tr("Only {0} will be left on the disk. Keep {1} anyway?", [fmtSize(Math.max(0, freeAfter)), fmtSize(total)]));
  }
  return true;
}

function SpaceLine({ space, bytes }: { space: Space; bytes?: number }) {
  const warn = spaceWarning(space);
  return (
    <>
      {warn && <Notice tone="warn">{warn} <a href="#/settings/storage">{tr("Storage settings")}</a></Notice>}
      <p className="faint small" style={{ margin: "0 0 12px" }}>
        {bytes != null
          ? bytes > 0
            ? tr("Files here: {0} · all collections {1} · {2} free on the disk", [fmtSize(bytes), fmtSize(space.used_bytes), fmtSize(space.free_bytes)])
            : tr("Links only, no files kept · {0} free on the disk", [fmtSize(space.free_bytes)])
          : space.used_bytes > 0 && tr("Kept files: {0} · {1} free on the disk", [fmtSize(space.used_bytes), fmtSize(space.free_bytes)])}
      </p>
    </>
  );
}

function Covers({ covers }: { covers: string[] }) {
  return (
    <div className={`collection-covers n${Math.min(4, covers.length)}`}>
      {covers.length ? covers.slice(0, 4).map((u) => <img key={u} className={u.startsWith("api/") ? "drawn" : ""} src={remoteImg(u)} alt="" loading="lazy" />) : <div className="thumb-ph" />}
    </div>
  );
}

function ItemPicture({ item }: { item: LocalItem }) {
  if (item.picture) return <img className={item.picture.startsWith("api/") ? "drawn" : ""} src={remoteImg(item.picture)} alt="" loading="lazy" />;
  const ext = (item.file_name ?? item.url).split("?")[0].split(".").pop()?.toUpperCase() ?? "";
  return <div className="thumb-ph">{item.kind === "page" ? "" : ext.length <= 4 ? ext : ""}</div>;
}

/** "✓ Printed" (or "✓ 3×") / "Printing" over the card's picture. */
function PrintedBadge({ item }: { item: LocalItem }) {
  const p = item.printed;
  if (p.printing) return <span className="printed-badge now">{tr("Printing now")}</span>;
  if (!p.count) return null;
  const when = p.last ? new Date(p.last * 1000).toLocaleDateString(locale, { day: "numeric", month: "short" }) : "";
  return (
    <span className="printed-badge" title={when ? tr("Last printed {0}", [when]) : undefined}>
      {p.count === 1 ? tr("✓ Printed") : tr("✓ Printed {0}×", [p.count])}
    </span>
  );
}

function itemMeta(item: LocalItem): string {
  const where = item.kind === "file" ? tr("Kept here") : item.kind === "link" ? tr("File link") : SITE[item.source] ?? "";
  return [item.author, where, item.kind === "file" && item.size_bytes ? fmtSize(item.size_bytes) : null].filter(Boolean).join(" · ");
}

const SITE: Record<string, string> = { makerworld: "MakerWorld", printables: "Printables", thingiverse: "Thingiverse" };

async function newCollection(): Promise<LocalCollection | null> {
  const title = prompt(tr("Name of the new collection"))?.trim();
  if (!title) return null;
  try {
    return await api.post<LocalCollection>("collections", { title });
  } catch (e) {
    toast((e as Error).message);
    return null;
  }
}

/** Upload files one by one into a collection; returns how many were kept. */
async function uploadTo(id: string, files: File[], space: Space | null): Promise<number> {
  if (space && !roomFor(files, space)) return 0;
  let kept = 0;
  let last: Space | null = null;
  for (const f of files) {
    const form = new FormData();
    form.append("file", f);
    try {
      const r = await api.upload<{ space: Space }>(`collections/${encodeURIComponent(id)}/upload`, form);
      kept++;
      last = r.space;
    } catch (e) {
      toast(tr("Couldn't keep {0}: {1}", [f.name, (e as Error).message]));
    }
  }
  const warn = last && spaceWarning(last);
  if (warn) toast(warn);
  return kept;
}

/** One of AirSlice's own collections. */
function LocalCollectionPage({ id, openModel, openJob }: { id: string; openModel: (url: string) => void; openJob: (id: string) => void }) {
  const [c, setC] = useState<LocalCollection | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [link, setLink] = useState("");
  const [busy, setBusy] = useState("");
  const [editing, setEditing] = useState(false);
  const [show, setShow] = useState<"all" | "todo" | "done">("all");
  const fileInput = useRef<HTMLInputElement>(null);
  const path = `collections/${encodeURIComponent(id)}`;
  const load = () => api.get<LocalCollection>(path).then(setC, (e) => setError((e as Error).message));
  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [id]);

  async function saveLink(url: string) {
    setBusy("link");
    setError(null);
    try {
      const r = await api.post<{ imported?: Imported }>(`${path}/links`, { url });
      if (r.imported) toast(importedText(r.imported));
      setLink("");
      await load();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy("");
    }
  }
  function submit(e: FormEvent) {
    e.preventDefault();
    if (link.trim()) void saveLink(link.trim());
  }
  async function paste() {
    try {
      const text = (await navigator.clipboard.readText()).trim();
      const url = text.match(/https?:\/\/\S+/)?.[0];
      if (!url) {
        setError(tr("The clipboard doesn't contain a link."));
        return;
      }
      void saveLink(url);
    } catch {
      setError(tr("Couldn't read the clipboard. Paste the link into the field instead."));
    }
  }
  async function upload(files: File[]) {
    setBusy("upload");
    setError(null);
    try {
      if (await uploadTo(id, files, c?.space ?? null)) await load();
    } finally {
      setBusy("");
    }
  }
  async function open(item: LocalItem) {
    if (editing || busy) return;
    if (item.kind === "page") {
      openModel(item.url);
      return;
    }
    setBusy(item.id);
    try {
      const job = await api.post<Job>(`${path}/items/${item.id}/job`);
      openJob(job.id);
    } catch (e) {
      setError((e as Error).message);
      setBusy("");
    }
  }
  async function remove(item: LocalItem) {
    if (item.kind === "file" && !confirm(tr("Remove “{0}”? The kept file is deleted.", [item.title]))) return;
    try {
      await api.del(`${path}/items/${item.id}`);
      await load();
    } catch (e) {
      toast((e as Error).message);
    }
  }
  async function rename() {
    const title = prompt(tr("New name"), c?.title)?.trim();
    if (!title || title === c?.title) return;
    try {
      await api.put(path, { title });
      await load();
    } catch (e) {
      toast((e as Error).message);
    }
  }
  async function removeAll() {
    if (!c) return;
    const files = c.items.filter((i) => i.kind === "file").length;
    const ask = files
      ? tr("Delete “{0}” and its {1} kept files ({2})?", [c.title, files, fmtSize(c.bytes)])
      : tr("Delete “{0}”?", [c.title]);
    if (!confirm(ask)) return;
    try {
      await api.del(path);
      location.hash = "#/explore";
    } catch (e) {
      toast((e as Error).message);
    }
  }
  const canPaste = typeof navigator !== "undefined" && !!navigator.clipboard?.readText;

  return (
    <main className="page">
      <a href="#/explore" className="settings-back">
        {tr("‹ Collections")}
      </a>
      <div className="row" style={{ alignItems: "baseline", gap: 8 }}>
        <h1 className="page-title grow" style={{ minWidth: 0 }}>{c?.title ?? tr("Collection")}</h1>
        {c && (
          <button type="button" className="btn ghost small" aria-pressed={editing} onClick={() => setEditing(!editing)}>
            {editing ? tr("Done") : tr("Edit")}
          </button>
        )}
      </div>
      <p className="faint small" style={{ marginTop: -6 }}>
        {tr("Private: kept in AirSlice only.")} {c && (c.items.length === 1 ? tr("1 model") : tr("{0} models", [c.items.length.toLocaleString(locale)]))}
      </p>
      {editing && c && (
        <div className="row" style={{ gap: 8, marginBottom: 12 }}>
          <button type="button" className="btn small" onClick={rename}>{tr("Rename")}</button>
          <button type="button" className="btn small danger" onClick={removeAll}>{tr("Delete collection")}</button>
        </div>
      )}
      {c && !editing && (
        <form className="panel" onSubmit={submit} style={{ marginBottom: 12 }}>
          <div className="row" style={{ gap: 8 }}>
            <input
              className="input grow"
              type="url"
              inputMode="url"
              value={link}
              onChange={(e) => setLink(e.target.value)}
              placeholder={tr("Paste a model link")}
              aria-label={tr("Link to save")}
              autoCapitalize="off"
              autoCorrect="off"
              spellCheck={false}
              disabled={busy !== ""}
            />
            <button className="btn small primary" disabled={busy !== "" || !link.trim()}>
              {busy === "link" ? tr("Saving…") : tr("Save")}
            </button>
          </div>
          <div className="row wrap" style={{ gap: 8, marginTop: 8 }}>
            {canPaste && (
              <button type="button" className="btn small" onClick={paste} disabled={busy !== ""}>
                {tr("Paste link")}
              </button>
            )}
            <button type="button" className="btn small" onClick={() => fileInput.current?.click()} disabled={busy !== ""}>
              {busy === "upload" ? tr("Uploading…") : tr("Upload 3MF or STL files")}
            </button>
          </div>
          <small className="faint" style={{ display: "block", marginTop: 8 }}>
            {tr("Links to MakerWorld, Printables or Thingiverse, or straight to a model file. Uploaded files are kept on the AirSlice server.")}{" "}
            {tr("A MakerWorld collection link adds every model in it.")}
          </small>
          <input
            ref={fileInput}
            type="file"
            hidden
            multiple
            onChange={(e) => {
              const all = Array.from(e.target.files ?? []);
              e.target.value = "";
              const ok = all.filter((f) => MODEL_EXTS.includes(f.name.split(".").pop()?.toLowerCase() ?? ""));
              for (const f of all) if (!ok.includes(f)) toast(tr("{0} isn't a 3MF, STL, OBJ or STEP file", [f.name]));
              if (ok.length) void upload(ok);
            }}
          />
        </form>
      )}
      {error && <Notice tone="err">{error}</Notice>}
      {c && <SpaceLine space={c.space} bytes={c.bytes} />}
      {!c && !error && <p className="faint">{tr("Loading…")}</p>}
      {c && c.items.length === 0 && <p className="faint">{tr("Nothing here yet. Paste a link or upload a file.")}</p>}
      {c && c.items.length > 0 && (
        <div className="segmented" role="group" aria-label={tr("Show")} style={{ marginBottom: 12 }}>
          {([
            ["all", tr("All ({0})", [c.items.length])],
            ["todo", tr("Not printed ({0})", [c.items.filter((i) => !i.printed.count).length])],
            ["done", tr("Printed ({0})", [c.items.filter((i) => i.printed.count).length])],
          ] as const).map(([k, label]) => (
            <button key={k} type="button" aria-pressed={show === k} onClick={() => setShow(k)}>
              {label}
            </button>
          ))}
        </div>
      )}
      <ul className="model-grid">
        {c?.items.filter((m) => show === "all" || (show === "done" ? m.printed.count > 0 : !m.printed.count)).map((m) => (
          <li key={m.id} className="model-cell">
            <button type="button" className={`model-card ${m.printed.count ? "was-printed" : ""}`} onClick={() => void open(m)} disabled={busy !== ""}>
              <ItemPicture item={m} />
              <PrintedBadge item={m} />
              <span className="model-card-title">{busy === m.id ? tr("Opening…") : m.title}</span>
              <span className="faint small ellipsis">{itemMeta(m)}</span>
            </button>
            {editing && (
              <button type="button" className="model-remove" aria-label={tr("Remove {0}", [m.title])} onClick={() => void remove(m)}>
                ✕
              </button>
            )}
          </li>
        ))}
      </ul>
    </main>
  );
}

/** "Save to collection": a link (model page or file link) or a job's model. */
export function SaveToCollection({ url, jobId, onClose }: { url?: string; jobId?: string; onClose: () => void }) {
  const [list, setList] = useState<LocalSummary[] | null>(null);
  const [space, setSpace] = useState<Space | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    api.get<{ collections: LocalSummary[]; space: Space }>("collections").then(
      (r) => {
        setList(r.collections);
        setSpace(r.space);
      },
      (e) => setError((e as Error).message),
    );
  }, []);
  const mwCollection = !jobId && makerworldCollection(url);
  async function save(id: string, title: string) {
    setBusy(true);
    setError(null);
    try {
      const r = jobId
        ? await api.post<{ space: Space }>(`collections/${encodeURIComponent(id)}/from-job`, { job_id: jobId })
        : await api.post<{ space: Space; imported?: Imported }>(`collections/${encodeURIComponent(id)}/links`, { url });
      const imp = (r as { imported?: Imported }).imported;
      toast(imp ? importedText(imp) : tr("Saved to {0}", [title]));
      const warn = spaceWarning(r.space);
      if (warn) toast(warn);
      onClose();
    } catch (e) {
      setError((e as Error).message);
      setBusy(false);
    }
  }
  return (
    <Sheet title={tr("Save to collection")} onClose={onClose}>
      {jobId && <p className="faint small" style={{ marginTop: 0 }}>{tr("An uploaded file is kept on the server; a model from a site is saved as a link.")}</p>}
      {mwCollection && <p className="faint small" style={{ marginTop: 0 }}>{tr("Every model in the MakerWorld collection is saved as a link. “New collection” takes its name.")}</p>}
      {busy && mwCollection && <Notice>{tr("Copying the collection…")}</Notice>}
      {space && spaceWarning(space) && <Notice tone="warn">{spaceWarning(space)}</Notice>}
      {error && <Notice tone="err">{error}</Notice>}
      {!list && !error && <p className="faint">{tr("Loading…")}</p>}
      <ul className="collections">
        {list?.map((c) => (
          <li key={c.id}>
            <button type="button" className="collection-card" disabled={busy} onClick={() => void save(c.id, c.title)}>
              <Covers covers={c.covers} />
              <div className="collection-meta">
                <span className="ellipsis collection-title">{c.title}</span>
                <span className="faint small">{c.count === 1 ? tr("1 model") : tr("{0} models", [c.count.toLocaleString(locale)])}</span>
              </div>
            </button>
          </li>
        ))}
        <li>
          <button
            type="button"
            className="collection-card new-collection"
            disabled={busy}
            onClick={async () => {
              if (mwCollection) {
                setBusy(true);
                setError(null);
                try {
                  const r = await api.post<{ collection: LocalCollection; imported: Imported }>("collections/import", { url });
                  toast(importedText(r.imported));
                  onClose();
                  location.hash = `#/explore/l/${r.collection.id}`;
                } catch (e) {
                  setError((e as Error).message);
                  setBusy(false);
                }
                return;
              }
              const c = await newCollection();
              if (c) void save(c.id, c.title);
            }}
          >
            <div className="collection-covers"><div className="thumb-ph">＋</div></div>
            <div className="collection-meta">
              <span className="ellipsis collection-title">{tr("New collection")}</span>
            </div>
          </button>
        </li>
      </ul>
    </Sheet>
  );
}

/** The list, kept while the app is open: opening a collection needs its name,
 * and each fetch costs three MakerWorld requests. */
let listCache: Collection[] | null = null;
async function loadList(): Promise<Collection[]> {
  if (!listCache) listCache = await api.get<Collection[]>("makerworld/collections");
  return listCache;
}

function NotLinked({ message }: { message: string }) {
  return (
    <Notice tone={message.includes("Settings") ? "warn" : "err"}>
      {message}{" "}
      {message.includes("Settings") && <a href="#/settings/sources">{tr("Open settings")}</a>}
    </Notice>
  );
}

/** AirSlice's own collections, then the account's MakerWorld collections. */
export function CollectionsView({ id, localId, openModel, openJob }: { id: string | null; localId: string | null; openModel: (url: string) => void; openJob: (id: string) => void }) {
  if (localId) return <LocalCollectionPage id={localId} openModel={openModel} openJob={openJob} />;
  return id ? <CollectionModels id={id} openModel={openModel} /> : <CollectionList />;
}

function CollectionList() {
  const [list, setList] = useState<Collection[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [local, setLocal] = useState<{ collections: LocalSummary[]; space: Space } | null>(null);
  useEffect(() => {
    loadList().then(setList, (e) => setError((e as Error).message));
    api.get<{ collections: LocalSummary[]; space: Space }>("collections").then(setLocal, () => undefined);
  }, []);
  const groups: [string, Collection[]][] = [
    [tr("Your collections"), list?.filter((c) => c.kind === "mine") ?? []],
    [tr("Collections you like"), list?.filter((c) => c.kind === "liked") ?? []],
    [tr("Downloaded"), list?.filter((c) => c.kind === "downloads") ?? []],
  ];
  return (
    <main className="page">
      <h1 className="page-title">{tr("Explore")}</h1>
      <p className="faint" style={{ marginTop: -6 }}>{tr("Your collections. Tap a model to read about it and print it.")}</p>
      <section>
        <h2 className="small">{tr("AirSlice collections")}</h2>
        <p className="faint small" style={{ margin: "-4px 0 8px" }}>{tr("Private, kept only in AirSlice: links and your own files.")}</p>
        {local && <SpaceLine space={local.space} />}
        <ul className="collections">
          {local?.collections.map((c) => (
            <li key={c.id}>
              <a href={`#/explore/l/${c.id}`} className="collection-card">
                <Covers covers={c.covers} />
                <div className="collection-meta">
                  <span className="ellipsis collection-title">{c.title}</span>
                  <span className="faint small">
                    {[c.count === 1 ? tr("1 model") : tr("{0} models", [c.count.toLocaleString(locale)]), c.printed ? tr("{0} printed", [c.printed]) : null, c.bytes ? fmtSize(c.bytes) : null].filter(Boolean).join(" · ")}
                  </span>
                </div>
              </a>
            </li>
          ))}
          <li>
            <button
              type="button"
              className="collection-card new-collection"
              onClick={async () => {
                const c = await newCollection();
                if (c) location.hash = `#/explore/l/${c.id}`;
              }}
            >
              <div className="collection-covers"><div className="thumb-ph">＋</div></div>
              <div className="collection-meta">
                <span className="ellipsis collection-title">{tr("New collection")}</span>
              </div>
            </button>
          </li>
        </ul>
      </section>
      {error && <NotLinked message={error} />}
      {!list && !error && <p className="faint">{tr("Loading…")}</p>}
      {list && list.length === 0 && <p className="faint">{tr("No collections on MakerWorld yet.")}</p>}
      {groups
        .filter(([, items]) => items.length > 0)
        .map(([title, items]) => (
          <section key={title}>
            <h2 className="small">{title}</h2>
            <ul className="collections">
              {items.map((c) => (
                <li key={c.id}>
                  <a href={`#/explore/c/${c.id}`} className="collection-card">
                    <div className={`collection-covers n${Math.min(4, c.covers.length)}`}>
                      {c.covers.length ? c.covers.slice(0, 4).map((u) => <img key={u} src={remoteImg(u)} alt="" loading="lazy" />) : <div className="thumb-ph" />}
                    </div>
                    <div className="collection-meta">
                      <span className="ellipsis collection-title">{c.kind === "downloads" ? tr("Downloads") : c.title}</span>
                      <span className="faint small">
                        {[c.count != null ? (c.count === 1 ? tr("1 model") : tr("{0} models", [c.count.toLocaleString(locale)])) : null, c.owner ? tr("by {0}", [c.owner]) : null]
                          .filter(Boolean)
                          .join(" · ")}
                      </span>
                    </div>
                  </a>
                </li>
              ))}
            </ul>
          </section>
        ))}
    </main>
  );
}

/** `route`: an id from the account's list, or one from a link with its site ("123.cn"). */
function CollectionModels({ id: route, openModel }: { id: string; openModel: (url: string) => void }) {
  const [, id, site] = route.match(/^(.*?)(?:\.(com|cn))?$/) ?? [route, route];
  const [china, setChina] = useState(site === "cn");
  const [models, setModels] = useState<CollectionModel[]>([]);
  const [total, setTotal] = useState<number | null>(null);
  const [title, setTitle] = useState<string>(id === "downloads" ? tr("Downloads") : "");
  const [saving, setSaving] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // Where the next page starts on MakerWorld's side, and whether there is one:
  // a short page ends it even when `total` counts hidden or deleted models.
  const [next, setNext] = useState(0);
  const [more, setMore] = useState(false);

  async function load(offset: number) {
    setBusy(true);
    try {
      const page = await api.get<{ total: number; models: CollectionModel[]; china: boolean; title?: string }>(
        `makerworld/collections/${encodeURIComponent(id)}?offset=${offset}&limit=${PAGE}${site ? `&china=${site === "cn"}` : ""}`,
      );
      if (page.title) setTitle(page.title);
      setChina(page.china);
      setModels((m) => (offset === 0 ? page.models : [...m, ...page.models.filter((x) => !m.some((y) => y.id === x.id))]));
      setTotal(page.total);
      setNext(offset + PAGE);
      setMore(page.models.length >= PAGE && offset + PAGE < page.total);
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  }
  useEffect(() => {
    void load(0);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [route]);

  return (
    <main className="page">
      <a href="#/explore" className="settings-back">
        {tr("‹ Collections")}
      </a>
      <h1 className="page-title">{title || tr("Collection")}</h1>
      {total != null && <p className="faint small" style={{ marginTop: -6 }}>{total === 1 ? tr("1 model") : tr("{0} models", [total.toLocaleString(locale)])}</p>}
      {/^\d+$/.test(id) && (
        <button type="button" className="btn small" style={{ marginBottom: 12 }} onClick={() => setSaving(true)}>
          {tr("Copy to an AirSlice collection")}
        </button>
      )}
      {saving && <SaveToCollection url={`https://makerworld.com${china ? ".cn" : ""}/en/collections/${id}`} onClose={() => setSaving(false)} />}
      {error && <NotLinked message={error} />}
      <ul className="model-grid">
        {models.map((m) => (
          <li key={m.id}>
            <button type="button" className="model-card" onClick={() => openModel(m.url)}>
              {m.cover ? <img src={remoteImg(m.cover)} alt="" loading="lazy" /> : <div className="thumb-ph" />}
              <span className="model-card-title">{m.title}</span>
              <span className="faint small ellipsis">
                {[m.author, m.prints ? tr("{0} prints", [m.prints.toLocaleString(locale)]) : null].filter(Boolean).join(" · ")}
              </span>
            </button>
          </li>
        ))}
      </ul>
      {more && (
        <button className="btn block" style={{ marginTop: 12 }} disabled={busy} onClick={() => load(next)}>
          {busy ? tr("Loading…") : tr("Show more")}
        </button>
      )}
      {total == null && busy && <p className="faint">{tr("Loading…")}</p>}
    </main>
  );
}

/** The same collections inside a dialog: pick a model instead of opening its page. */
export type Pick = { url: string } | { collection_id: string; item_id: string };

export function CollectionPicker({ disabled, onPick }: { disabled: boolean; onPick: (pick: Pick) => void }) {
  const [list, setList] = useState<Collection[] | null>(null);
  const [local, setLocal] = useState<LocalSummary[] | null>(null);
  const [openLocal, setOpenLocal] = useState<LocalCollection | null>(null);
  const [open, setOpen] = useState<Collection | null>(null);
  const [models, setModels] = useState<CollectionModel[]>([]);
  const [more, setMore] = useState(false);
  const [next, setNext] = useState(0);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    loadList().then(setList, (e) => setError((e as Error).message));
    api.get<{ collections: LocalSummary[] }>("collections").then((r) => setLocal(r.collections), () => undefined);
  }, []);

  async function load(c: Collection, offset: number) {
    setBusy(true);
    setError(null);
    try {
      const page = await api.get<{ total: number; models: CollectionModel[] }>(`makerworld/collections/${encodeURIComponent(c.id)}?offset=${offset}&limit=${PAGE}`);
      setModels((m) => (offset === 0 ? page.models : [...m, ...page.models.filter((x) => !m.some((y) => y.id === x.id))]));
      setNext(offset + PAGE);
      setMore(page.models.length >= PAGE && offset + PAGE < page.total);
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  }
  const name = (c: Collection) => (c.kind === "downloads" ? tr("Downloads") : c.title);

  if (openLocal) {
    const c = openLocal;
    return (
      <>
        <button type="button" className="linkish settings-back" onClick={() => setOpenLocal(null)}>
          {tr("‹ Collections")}
        </button>
        <h3 style={{ margin: "4px 0 10px" }}>{c.title}</h3>
        <ul className="model-grid">
          {c.items.map((m) => (
            <li key={m.id} className="model-cell">
              <button
                type="button"
                className="model-card"
                disabled={disabled}
                onClick={() => onPick(m.kind === "file" ? { collection_id: c.id, item_id: m.id } : { url: m.url })}
              >
                <ItemPicture item={m} />
                <PrintedBadge item={m} />
                <span className="model-card-title">{m.title}</span>
                <span className="faint small ellipsis">{itemMeta(m)}</span>
              </button>
            </li>
          ))}
        </ul>
        {c.items.length === 0 && <p className="faint">{tr("No models here.")}</p>}
      </>
    );
  }
  if (open) {
    return (
      <>
        <button type="button" className="linkish settings-back" onClick={() => { setOpen(null); setModels([]); setError(null); }}>
          {tr("‹ Collections")}
        </button>
        <h3 style={{ margin: "4px 0 10px" }}>{name(open)}</h3>
        {error && <NotLinked message={error} />}
        <ul className="model-grid">
          {models.map((m) => (
            <li key={m.id}>
              <button type="button" className="model-card" disabled={disabled} onClick={() => onPick({ url: m.url })}>
                {m.cover ? <img src={remoteImg(m.cover)} alt="" loading="lazy" /> : <div className="thumb-ph" />}
                <span className="model-card-title">{m.title}</span>
                {m.author && <span className="faint small ellipsis">{m.author}</span>}
              </button>
            </li>
          ))}
        </ul>
        {busy && <p className="faint">{tr("Loading…")}</p>}
        {!busy && !error && models.length === 0 && <p className="faint">{tr("No models here.")}</p>}
        {more && !busy && (
          <button className="btn block" style={{ marginTop: 12 }} onClick={() => load(open, next)}>
            {tr("Show more")}
          </button>
        )}
      </>
    );
  }
  return (
    <>
      {local && local.length > 0 && (
        <>
          <h3 className="small" style={{ margin: "0 0 8px" }}>{tr("AirSlice collections")}</h3>
          <ul className="collections">
            {local.map((c) => (
              <li key={`local-${c.id}`}>
                <button
                  type="button"
                  className="collection-card"
                  onClick={() => api.get<LocalCollection>(`collections/${encodeURIComponent(c.id)}`).then(setOpenLocal, (e) => setError((e as Error).message))}
                >
                  <Covers covers={c.covers} />
                  <div className="collection-meta">
                    <span className="ellipsis collection-title">{c.title}</span>
                    <span className="faint small">{c.count === 1 ? tr("1 model") : tr("{0} models", [c.count.toLocaleString(locale)])}</span>
                  </div>
                </button>
              </li>
            ))}
          </ul>
          <h3 className="small" style={{ margin: "0 0 8px" }}>MakerWorld</h3>
        </>
      )}
      {error && <NotLinked message={error} />}
      {!list && !error && <p className="faint">{tr("Loading…")}</p>}
      {list && list.length === 0 && <p className="faint">{tr("No collections on MakerWorld yet.")}</p>}
      <ul className="collections">
        {list?.map((c) => (
          <li key={`${c.kind}-${c.id}`}>
            <button type="button" className="collection-card" onClick={() => { setOpen(c); void load(c, 0); }}>
              <div className={`collection-covers n${Math.min(4, c.covers.length)}`}>
                {c.covers.length ? c.covers.slice(0, 4).map((u) => <img key={u} src={remoteImg(u)} alt="" loading="lazy" />) : <div className="thumb-ph" />}
              </div>
              <div className="collection-meta">
                <span className="ellipsis collection-title">{name(c)}</span>
                {c.count != null && <span className="faint small">{c.count === 1 ? tr("1 model") : tr("{0} models", [c.count.toLocaleString(locale)])}</span>}
              </div>
            </button>
          </li>
        ))}
      </ul>
    </>
  );
}
