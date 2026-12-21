//! Private collections (`crate::collections`).

use super::jobs::{JobView, view};
use crate::{
    collections::{self, CollectionItem, LocalCollection, Space},
    error::{ApiResult, AppError},
    state::Shared,
};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, header},
    response::IntoResponse,
};
use serde::{Deserialize, Serialize};

fn bad(e: anyhow::Error) -> AppError {
    let m = format!("{e:#}");
    if m.contains("not found") || m.contains("isn't in this collection") { AppError::not_found(m) } else { AppError::bad_request(m) }
}

/// A collection in the list: up to four pictures, like MakerWorld's.
#[derive(Serialize)]
pub struct Summary {
    id: String,
    title: String,
    count: usize,
    covers: Vec<String>,
    bytes: u64,
    updated_at: i64,
    /// Models printed at least once.
    printed: usize,
}

fn picture(c: &LocalCollection, i: &CollectionItem) -> Option<String> {
    if i.has_thumbnail {
        Some(format!("api/collections/{}/items/{}/thumbnail", c.id, i.id))
    } else {
        i.cover.clone()
    }
}

#[derive(Serialize)]
pub struct ListView {
    collections: Vec<Summary>,
    space: Space,
}

pub async fn list(State(state): State<Shared>) -> Json<ListView> {
    let list = collections::list(&state).await;
    let jobs = state.store.read(|d| d.jobs.clone()).await;
    let collections = list
        .iter()
        .map(|c| Summary {
            id: c.id.clone(),
            title: c.title.clone(),
            count: c.items.len(),
            covers: c.items.iter().filter_map(|i| picture(c, i)).take(4).collect(),
            bytes: c.items.iter().map(|i| i.size_bytes).sum(),
            updated_at: c.updated_at,
            printed: c.items.iter().filter(|i| collections::printed(&c.id, i, &jobs).count > 0).count(),
        })
        .collect();
    Json(ListView { collections, space: collections::space(&state).await })
}

#[derive(Serialize)]
pub struct ItemView {
    #[serde(flatten)]
    item: CollectionItem,
    /// Cover or kept picture, for `remoteImg` / an `<img>`.
    picture: Option<String>,
    /// `page` (opens the model page), `file` (kept here) or `link` (a file link).
    kind: &'static str,
    printed: collections::Printed,
}

#[derive(Serialize)]
pub struct CollectionView {
    id: String,
    title: String,
    created_at: i64,
    updated_at: i64,
    items: Vec<ItemView>,
    bytes: u64,
    space: Space,
}

fn item_view(c: &LocalCollection, i: &CollectionItem, jobs: &[crate::models::Job]) -> ItemView {
    let kind = if i.is_file() {
        "file"
    } else if i.source == crate::models::Source::Link {
        "link"
    } else {
        "page"
    };
    ItemView { item: i.clone(), picture: picture(c, i), kind, printed: collections::printed(&c.id, i, jobs) }
}

async fn collection_view(state: &Shared, c: LocalCollection) -> CollectionView {
    let jobs = state.store.read(|d| d.jobs.clone()).await;
    CollectionView {
        id: c.id.clone(),
        title: c.title.clone(),
        created_at: c.created_at,
        updated_at: c.updated_at,
        items: c.items.iter().map(|i| item_view(&c, i, &jobs)).collect(),
        bytes: c.items.iter().map(|i| i.size_bytes).sum(),
        space: collections::space(state).await,
    }
}

pub async fn get(State(state): State<Shared>, Path(id): Path<String>) -> ApiResult<Json<CollectionView>> {
    let c = collections::get(&state, &id).await.map_err(bad)?;
    Ok(Json(collection_view(&state, c).await))
}

#[derive(Deserialize)]
pub struct TitleBody {
    title: String,
}

pub async fn create(State(state): State<Shared>, Json(body): Json<TitleBody>) -> ApiResult<Json<CollectionView>> {
    let c = collections::create(&state, &body.title).await.map_err(bad)?;
    Ok(Json(collection_view(&state, c).await))
}

pub async fn rename(State(state): State<Shared>, Path(id): Path<String>, Json(body): Json<TitleBody>) -> ApiResult<Json<CollectionView>> {
    let c = collections::rename(&state, &id, &body.title).await.map_err(bad)?;
    Ok(Json(collection_view(&state, c).await))
}

pub async fn delete(State(state): State<Shared>, Path(id): Path<String>) -> ApiResult<Json<serde_json::Value>> {
    collections::delete(&state, &id).await.map_err(bad)?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// The item that was added, and the disk use after it (the app warns).
#[derive(Serialize)]
pub struct Added {
    item: ItemView,
    space: Space,
}

async fn added(state: &Shared, id: &str, item: CollectionItem) -> ApiResult<Json<Added>> {
    let c = collections::get(state, id).await.map_err(bad)?;
    let jobs = state.store.read(|d| d.jobs.clone()).await;
    Ok(Json(Added { item: item_view(&c, &item, &jobs), space: collections::space(state).await }))
}

#[derive(Deserialize)]
pub struct LinkBody {
    url: String,
}

/// A model link, or a MakerWorld collection link: then every model in it.
pub async fn add_link(State(state): State<Shared>, Path(id): Path<String>, Json(body): Json<LinkBody>) -> ApiResult<Json<serde_json::Value>> {
    if crate::sources::makerworld::collection_link(&body.url).is_some() {
        let imported = collections::import_makerworld(&state, &id, &body.url).await.map_err(bad)?;
        return Ok(Json(serde_json::json!({ "imported": imported, "space": collections::space(&state).await })));
    }
    let item = collections::add_link(&state, &id, &body.url).await.map_err(bad)?;
    let Json(a) = added(&state, &id, item).await?;
    Ok(Json(serde_json::to_value(a).map_err(|e| AppError::from(anyhow::anyhow!(e)))?))
}

/// `POST collections/import {url}`: a new collection from a MakerWorld collection.
pub async fn import(State(state): State<Shared>, Json(body): Json<LinkBody>) -> ApiResult<Json<serde_json::Value>> {
    let (c, imported) = collections::create_from_makerworld(&state, &body.url).await.map_err(bad)?;
    let view = collection_view(&state, c).await;
    Ok(Json(serde_json::json!({ "collection": view, "imported": imported })))
}

pub async fn upload(State(state): State<Shared>, Path(id): Path<String>, headers: HeaderMap, mut multipart: axum::extract::Multipart) -> ApiResult<Json<Added>> {
    // The whole request's size: a little more than the file, good enough to refuse early.
    let expected = headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<u64>().ok()).map(|n| n.saturating_sub(1024));
    while let Some(field) = multipart.next_field().await.map_err(|e| AppError::bad_request(e.to_string()))? {
        if field.name() != Some("file") {
            continue;
        }
        let name = field.file_name().unwrap_or("upload.3mf").to_string();
        let item = collections::add_upload(&state, &id, &name, expected, field).await.map_err(bad)?;
        return added(&state, &id, item).await;
    }
    Err(AppError::bad_request("no file in the upload (use the form field \"file\")"))
}

#[derive(Deserialize)]
pub struct FromJob {
    job_id: String,
}

pub async fn add_from_job(State(state): State<Shared>, Path(id): Path<String>, Json(body): Json<FromJob>) -> ApiResult<Json<Added>> {
    let item = collections::add_from_job(&state, &id, &body.job_id).await.map_err(bad)?;
    added(&state, &id, item).await
}

pub async fn remove_item(State(state): State<Shared>, Path((id, item)): Path<(String, String)>) -> ApiResult<Json<serde_json::Value>> {
    collections::remove_item(&state, &id, &item).await.map_err(bad)?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn thumbnail(State(state): State<Shared>, Path((id, item)): Path<(String, String)>) -> ApiResult<impl IntoResponse> {
    let bytes = collections::thumbnail(&state, &id, &item).await.map_err(|e| AppError::not_found(format!("{e:#}")))?;
    Ok(([(header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, "private, max-age=86400")], bytes))
}

/// A job from a kept file or a file link.
pub async fn start_job(State(state): State<Shared>, Path((id, item)): Path<(String, String)>) -> ApiResult<Json<JobView>> {
    let job = collections::start_job(&state, &id, &item).await.map_err(bad)?;
    Ok(Json(view(&state, job).await))
}

#[derive(Deserialize)]
pub struct ToPlate {
    collection_id: String,
    item_id: String,
}

/// `POST jobs/{id}/extras/from-collection`.
pub async fn add_to_plate(State(state): State<Shared>, Path(job): Path<String>, Json(body): Json<ToPlate>) -> ApiResult<Json<JobView>> {
    let job = collections::add_to_plate(&state, &job, &body.collection_id, &body.item_id).await.map_err(bad)?;
    Ok(Json(view(&state, job).await))
}
