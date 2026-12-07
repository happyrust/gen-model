//! E3D DRAFT (`PADD`) 2D drawing sheet endpoints (`/api/v1/draft/*`).

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use e3d_draft::check::{CheckReport, check_sheet};
use e3d_draft::padd::attrs::decode_imgele_png;
use e3d_draft::{
    ComposedSheet, DraftError, DraftProject, DrawItem, ItemMeta, LayerKind, ProjectPaths,
    RenderOptions, Theme, compose_sheet, render_svg,
};
use e3d_io::RefNo;
use e3d_io::picture::thumbnail;
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use super::ApiError;

/// Lazy, request-scoped handle cache for reading E3D `PADD` drawings from disk.
#[derive(Clone)]
pub struct DraftProjectProvider {
    project: String,
    mdb: String,
    paths_override: Option<ProjectPaths>,
    cache: Arc<RwLock<Option<Arc<DraftProject>>>>,
    open_lock: Arc<tokio::sync::Mutex<()>>,
}

impl DraftProjectProvider {
    pub fn new(project: String, mdb: String) -> Self {
        Self {
            project,
            mdb,
            paths_override: None,
            cache: Arc::new(RwLock::new(None)),
            open_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    pub fn with_paths(project: String, mdb: String, paths: ProjectPaths) -> Self {
        Self {
            project,
            mdb,
            paths_override: Some(paths),
            cache: Arc::new(RwLock::new(None)),
            open_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    fn resolve_project_paths(&self) -> ProjectPaths {
        if let Some(paths) = &self.paths_override {
            return paths.clone();
        }
        let db_option = aios_core::get_db_option();
        let closure = aios_database::data_interface::mdb_closure::resolve_for(db_option);
        let plan = closure.watch_dir_plan();

        let mut db_dirs = Vec::new();
        let mut ref_db_dirs = Vec::new();
        let mut pic_dirs = Vec::new();
        let mut seen_pics = HashSet::new();

        for entry in &plan.projects {
            let is_primary = entry.project.eq_ignore_ascii_case(&self.project);
            if is_primary {
                db_dirs.extend(entry.db_dirs.iter().cloned());
            } else {
                ref_db_dirs.extend(entry.db_dirs.iter().cloned());
            }
            if let Some(root) = &entry.root {
                collect_pic_subdirs(root, &mut seen_pics, &mut pic_dirs);
            }
        }

        if db_dirs.is_empty() && !db_option.project_path.trim().is_empty() {
            let project_dir = PathBuf::from(db_option.project_path.trim()).join(&self.project);
            if project_dir.is_dir()
                && let Ok(entries) = std::fs::read_dir(&project_dir)
            {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if !path.is_dir() {
                        continue;
                    }
                    let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                    if name.ends_with("pic") {
                        if seen_pics.insert(path.clone()) {
                            pic_dirs.push(path);
                        }
                    } else if !name.starts_with('.') {
                        db_dirs.push(path);
                    }
                }
            }
        }

        let e3d_version = aios_database::options::get_db_option_ext().e3d_version;
        ProjectPaths {
            db_dirs,
            ref_db_dirs,
            pic_dirs,
            schema_dir: detect_e3d_schema_dir(e3d_version.as_deref()),
        }
    }

    async fn get_or_open(&self, refresh: bool) -> Result<Arc<DraftProject>, DraftError> {
        if !refresh {
            let guard = self.cache.read().await;
            if let Some(proj) = guard.as_ref() {
                return Ok(Arc::clone(proj));
            }
        }

        let _open_guard = self.open_lock.lock().await;
        if !refresh {
            let guard = self.cache.read().await;
            if let Some(proj) = guard.as_ref() {
                return Ok(Arc::clone(proj));
            }
        }

        let provider = self.clone();
        let res = tokio::task::spawn_blocking(move || {
            let paths = provider.resolve_project_paths();
            DraftProject::open(&paths).map(Arc::new)
        })
        .await
        .map_err(|err| DraftError::Io {
            path: PathBuf::from("."),
            source: std::io::Error::other(format!("draft open task aborted: {err}")),
        })?;

        match res {
            Ok(opened) => {
                let mut guard = self.cache.write().await;
                *guard = Some(Arc::clone(&opened));
                Ok(opened)
            }
            Err(err) => {
                if refresh {
                    let mut guard = self.cache.write().await;
                    *guard = None;
                }
                Err(err)
            }
        }
    }
}

fn collect_pic_subdirs(root: &Path, seen: &mut HashSet<PathBuf>, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir()
            && entry
                .file_name()
                .to_string_lossy()
                .to_ascii_lowercase()
                .ends_with("pic")
            && seen.insert(path.clone())
        {
            out.push(path);
        }
    }
}

fn pack_supports_padd(pack_dir: &Path) -> bool {
    e3d_io::schema::SchemaPack::open(pack_dir)
        .is_ok_and(|pack| pack.attlib().is_ok() && pack.template("PADD").is_ok())
}

fn resolve_schema_dir_from_roots(roots: &[PathBuf], version_hint: Option<&str>) -> Option<PathBuf> {
    let mut versions = Vec::new();
    if let Some(raw) = version_hint.map(str::trim).filter(|v| !v.is_empty())
        && let Some(ver) = e3d_io::schema::version_by_id(raw)
    {
        versions.push(ver.id);
    }
    if !versions.contains(&"e3d31") {
        versions.push("e3d31");
    }

    for root in roots {
        for ver in &versions {
            let candidate = root.join(ver);
            if pack_supports_padd(&candidate) {
                return Some(candidate);
            }
        }
        if pack_supports_padd(root) {
            return Some(root.clone());
        }
    }
    None
}

fn detect_e3d_schema_dir_with(
    env_root: Option<&std::ffi::OsStr>,
    exe_path: Option<&Path>,
    bundled_root: PathBuf,
    version_hint: Option<&str>,
) -> PathBuf {
    let mut roots = Vec::new();
    if let Some(env_val) = env_root
        && !env_val.is_empty()
    {
        roots.push(PathBuf::from(env_val));
    }
    if let Some(exe) = exe_path
        && let Some(bin_dir) = exe.parent()
    {
        roots.push(bin_dir.join("schema"));
        if let Some(site_dir) = bin_dir.parent() {
            roots.push(site_dir.join("schema"));
        }
    }
    roots.push(bundled_root);
    roots.push(PathBuf::from("vendor/e3d-io/schema"));
    roots.push(PathBuf::from("../vendor/e3d-io/schema"));
    roots.push(PathBuf::from("../e3d-io/schema"));
    roots.push(PathBuf::from("schema"));

    resolve_schema_dir_from_roots(&roots, version_hint).unwrap_or_default()
}

fn detect_e3d_schema_dir(version_hint: Option<&str>) -> PathBuf {
    let env_root = std::env::var_os("AIOS_E3D_SCHEMA_ROOT");
    let exe_path = std::env::current_exe().ok();
    // PADD templates only ship in e3d31; unlike direct_store.rs (default e3d210),
    // DRAFT endpoints always resolve a PADD-capable pack and fall back to e3d31.
    detect_e3d_schema_dir_with(
        env_root.as_deref(),
        exe_path.as_deref(),
        e3d_io::bundled_schema_root(),
        version_hint,
    )
}

pub(crate) fn parse_draft_refno(raw: &str) -> Result<RefNo, ApiError> {
    let trimmed = raw.trim().trim_start_matches('=');
    let mut parts = trimmed.split(['/', '_']);
    let (Some(w0_s), Some(w1_s), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(ApiError::bad_request(format!(
            "非法参考号格式（期望 w0/w1 或 w0_w1）：{raw}"
        )));
    };
    let w0: u32 = w0_s.parse().map_err(|_| {
        ApiError::bad_request(format!("非法参考号高位：{raw}"))
    })?;
    let w1: u32 = w1_s.parse().map_err(|_| {
        ApiError::bad_request(format!("非法参考号低位：{raw}"))
    })?;
    if w0 == 0 || w1 == 0 {
        return Err(ApiError::bad_request(format!(
            "参考号分量必须为正整数：{raw}"
        )));
    }
    Ok(RefNo::new(w0, w1))
}

fn parse_theme(raw: Option<&str>) -> Theme {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("light" | "white" | "white_paper") => Theme::WhitePaper,
        _ => Theme::CadDark,
    }
}

fn theme_key(theme: Theme) -> &'static str {
    match theme {
        Theme::CadDark => "cad_dark",
        Theme::WhitePaper => "white_paper",
    }
}

fn refno_key(refno: RefNo) -> String {
    format!("{}_{}", refno.word0, refno.word1)
}

fn layer_kind_str(kind: LayerKind) -> &'static str {
    match kind {
        LayerKind::Paper => "paper",
        LayerKind::Background => "background",
        LayerKind::ViewGraphics => "view_graphics",
        LayerKind::ViewFrame => "view_frame",
        LayerKind::Annotation => "annotation",
    }
}

fn map_draft_error(err: DraftError) -> ApiError {
    match err {
        DraftError::SheetNotFound { .. } => ApiError::not_found(err.to_string()),
        DraftError::NoPaddDatabase { .. } => {
            ApiError::not_found("未找到当前工程的 DRAFT (PADD) 图纸库")
        }
        DraftError::UnexpectedNoun { .. } => ApiError::bad_request(err.to_string()),
        other => ApiError::from_domain(anyhow::anyhow!(other)),
    }
}

#[derive(Debug, Deserialize)]
pub struct DraftSheetsQuery {
    q: Option<String>,
    owner: Option<String>,
    refresh: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct DraftDetailQuery {
    theme: Option<String>,
    check: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct DraftSvgQuery {
    theme: Option<String>,
    download: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DraftSheetListItem {
    pub refno: String,
    pub refno_key: String,
    pub name: String,
    pub owner_name: String,
    pub owner_noun: String,
    pub title: String,
    pub width_mm: f64,
    pub height_mm: f64,
    pub has_picture: bool,
    pub has_thumbnail: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct DraftSheetsResponse {
    pub project: String,
    pub mdb: String,
    pub total: usize,
    pub sheets: Vec<DraftSheetListItem>,
    pub notice: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DraftLayerMeta {
    pub id: String,
    pub name: String,
    pub kind: &'static str,
    pub visible: bool,
    pub item_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct DraftElementRef {
    pub refno: String,
    pub refno_key: String,
    pub noun: String,
    pub name: String,
    pub layer: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DraftCheckSummary {
    pub positions_checked: usize,
    pub position_mismatches: usize,
    pub texts_checked: usize,
    pub texts_resolved: usize,
    pub texts_cached_fallback: usize,
    pub text_mismatches: usize,
    pub drawn_by_noun: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DraftSheetDetailResponse {
    pub refno: String,
    pub refno_key: String,
    pub name: String,
    pub owner_name: String,
    pub title: String,
    pub width_mm: f64,
    pub height_mm: f64,
    pub theme: &'static str,
    pub svg: String,
    pub layers: Vec<DraftLayerMeta>,
    pub elements: Vec<DraftElementRef>,
    pub warnings: Vec<String>,
    pub check: Option<DraftCheckSummary>,
}

fn draw_item_meta(item: &DrawItem) -> &ItemMeta {
    match item {
        DrawItem::Polyline { meta, .. }
        | DrawItem::Text { meta, .. }
        | DrawItem::Marker { meta, .. }
        | DrawItem::Image { meta, .. } => meta,
    }
}

fn collect_elements(composed: &ComposedSheet) -> Vec<DraftElementRef> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for layer in &composed.layers {
        for item in &layer.items {
            let meta = draw_item_meta(item);
            if meta.noun == "SHEE" {
                continue;
            }
            let Some(r) = meta.refno else {
                continue;
            };
            if seen.insert((r, meta.noun.clone())) {
                out.push(DraftElementRef {
                    refno: r.to_string(),
                    refno_key: refno_key(r),
                    noun: meta.noun.clone(),
                    name: meta.name.clone(),
                    layer: meta.layer.clone(),
                });
            }
        }
    }
    out
}

fn summarize_check(report: &CheckReport) -> DraftCheckSummary {
    DraftCheckSummary {
        positions_checked: report.positions_checked,
        position_mismatches: report.position_mismatches.len(),
        texts_checked: report.texts_checked,
        texts_resolved: report.texts_resolved,
        texts_cached_fallback: report.texts_cached_fallback,
        text_mismatches: report.text_mismatches.len(),
        drawn_by_noun: report.drawn_by_noun.clone(),
    }
}

fn read_sheet_thumbnail_png(project: &DraftProject, refno: RefNo) -> Option<Vec<u8>> {
    let elem = project.element(refno);
    if !elem.exists().ok().unwrap_or(false) {
        return None;
    }
    if elem.element_type().ok().as_deref() != Some("SHEE") {
        return None;
    }
    if let Ok(Some(t)) = thumbnail(&elem)
        && !t.png.is_empty()
    {
        return Some(t.png);
    }
    let members = elem.member_refnos().ok()?;
    for child_ref in members {
        let child = project.element(child_ref);
        if child.element_type().ok().as_deref() == Some("IMGELE")
            && let Some(png) = decode_imgele_png(&child)
        {
            return Some(png);
        }
    }
    None
}

fn compose_and_render(
    project: &DraftProject,
    refno: RefNo,
    theme: Theme,
    include_check: bool,
) -> Result<(ComposedSheet, String, Option<CheckReport>), DraftError> {
    let sheet_elem = project.element(refno);
    if !sheet_elem.exists().ok().unwrap_or(false) {
        return Err(DraftError::SheetNotFound {
            query: refno.to_string(),
        });
    }
    let spec = project.parse_sheet(refno)?;
    let (pic, pic_warn) = project.load_picture_best_effort(&sheet_elem)?;
    let mut composed = compose_sheet(project, &spec, pic.as_ref());
    if let Some(warn) = pic_warn {
        composed.warnings.push(warn);
    }
    let svg = render_svg(
        &composed,
        &RenderOptions {
            theme,
            padding_mm: 10.0,
            show_paper_border: true,
        },
    );
    let report = include_check.then(|| check_sheet(project, &spec));
    Ok((composed, svg, report))
}

pub async fn draft_sheets_list(
    State(provider): State<DraftProjectProvider>,
    Query(query): Query<DraftSheetsQuery>,
) -> Result<axum::Json<DraftSheetsResponse>, ApiError> {
    let refresh = query.refresh.unwrap_or(false);
    let proj = match provider.get_or_open(refresh).await {
        Ok(proj) => proj,
        Err(DraftError::NoPaddDatabase { .. }) => {
            return Ok(axum::Json(DraftSheetsResponse {
                project: provider.project,
                mdb: provider.mdb,
                total: 0,
                sheets: Vec::new(),
                notice: Some("当前工程未找到 PADD（DRAFT）图纸库".to_string()),
            }));
        }
        Err(err) => return Err(map_draft_error(err)),
    };

    let q_filter = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let owner_filter = query
        .owner
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    let items = tokio::task::spawn_blocking(move || -> Result<Vec<DraftSheetListItem>, DraftError> {
        let mut summaries = proj.sheets()?;
        if summaries.is_empty() {
            summaries = proj.all_sheets()?;
        }
        let mut items = Vec::with_capacity(summaries.len());
        for s in summaries {
            let ref_str = s.refno.to_string();
            let key_str = refno_key(s.refno);
            if let Some(ref owner) = owner_filter
                && !s.owner_name.to_ascii_lowercase().contains(owner)
            {
                continue;
            }
            if let Some(ref q) = q_filter {
                let matched = s.name.to_ascii_lowercase().contains(q)
                    || s.owner_name.to_ascii_lowercase().contains(q)
                    || s.title.to_ascii_lowercase().contains(q)
                    || ref_str.to_ascii_lowercase().contains(q)
                    || key_str.to_ascii_lowercase().contains(q);
                if !matched {
                    continue;
                }
            }
            items.push(DraftSheetListItem {
                refno: ref_str,
                refno_key: key_str,
                name: if s.name.is_empty() {
                    s.refno.to_string()
                } else {
                    s.name
                },
                owner_name: s.owner_name,
                owner_noun: s.owner_noun,
                title: s.title,
                width_mm: s.size_mm.0,
                height_mm: s.size_mm.1,
                has_picture: s.pic_path.is_some(),
                has_thumbnail: s.has_thumbnail,
            });
        }
        Ok(items)
    })
    .await
    .map_err(|err| ApiError::from_domain(anyhow::anyhow!("draft list task aborted: {err}")))?
    .map_err(map_draft_error)?;

    Ok(axum::Json(DraftSheetsResponse {
        project: provider.project,
        mdb: provider.mdb,
        total: items.len(),
        sheets: items,
        notice: None,
    }))
}

pub async fn draft_sheet_detail(
    State(provider): State<DraftProjectProvider>,
    AxumPath(raw_refno): AxumPath<String>,
    Query(query): Query<DraftDetailQuery>,
) -> Result<axum::Json<DraftSheetDetailResponse>, ApiError> {
    let refno = parse_draft_refno(&raw_refno)?;
    let theme = parse_theme(query.theme.as_deref());
    let include_check = query.check.unwrap_or(true);
    let proj = provider.get_or_open(false).await.map_err(map_draft_error)?;

    let (composed, svg, report) = tokio::task::spawn_blocking(move || {
        compose_and_render(&proj, refno, theme, include_check)
    })
    .await
    .map_err(|err| ApiError::from_domain(anyhow::anyhow!("draft compose task aborted: {err}")))?
    .map_err(map_draft_error)?;

    let layers = composed
        .layers
        .iter()
        .map(|l| DraftLayerMeta {
            id: l.id.clone(),
            name: l.name.clone(),
            kind: layer_kind_str(l.kind),
            visible: l.visible,
            item_count: l.items.len(),
        })
        .collect();
    let elements = collect_elements(&composed);

    Ok(axum::Json(DraftSheetDetailResponse {
        refno: composed.refno.to_string(),
        refno_key: refno_key(composed.refno),
        name: if composed.name.is_empty() {
            composed.refno.to_string()
        } else {
            composed.name
        },
        owner_name: composed.owner_name,
        title: composed.title,
        width_mm: composed.width_mm,
        height_mm: composed.height_mm,
        theme: theme_key(theme),
        svg,
        layers,
        elements,
        warnings: composed.warnings,
        check: report.as_ref().map(summarize_check),
    }))
}

pub async fn draft_sheet_svg(
    State(provider): State<DraftProjectProvider>,
    AxumPath(raw_refno): AxumPath<String>,
    Query(query): Query<DraftSvgQuery>,
) -> Result<Response, ApiError> {
    let refno = parse_draft_refno(&raw_refno)?;
    let theme = parse_theme(query.theme.as_deref());
    let download = query.download.unwrap_or(false);
    let proj = provider.get_or_open(false).await.map_err(map_draft_error)?;

    let (_, svg, _) =
        tokio::task::spawn_blocking(move || compose_and_render(&proj, refno, theme, false))
            .await
            .map_err(|err| ApiError::from_domain(anyhow::anyhow!("draft svg task aborted: {err}")))?
            .map_err(map_draft_error)?;

    let mut response = (StatusCode::OK, svg).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("image/svg+xml; charset=utf-8"),
    );
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if download {
        let disp = format!("attachment; filename=\"draft-{}.svg\"", refno_key(refno));
        if let Ok(val) = HeaderValue::from_str(&disp) {
            response.headers_mut().insert(header::CONTENT_DISPOSITION, val);
        }
    } else {
        response.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; sandbox"),
        );
    }
    Ok(response)
}

pub async fn draft_sheet_thumbnail(
    State(provider): State<DraftProjectProvider>,
    AxumPath(raw_refno): AxumPath<String>,
) -> Result<Response, ApiError> {
    let refno = parse_draft_refno(&raw_refno)?;
    let proj = provider.get_or_open(false).await.map_err(map_draft_error)?;

    let png_opt = tokio::task::spawn_blocking(move || read_sheet_thumbnail_png(&proj, refno))
        .await
        .map_err(|err| {
            ApiError::from_domain(anyhow::anyhow!("draft thumbnail task aborted: {err}"))
        })?;

    let Some(png) = png_opt else {
        return Err(ApiError::not_found(format!(
            "图纸 {} 没有嵌入缩略图",
            refno
        )));
    };

    let mut response = (StatusCode::OK, png).into_response();
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
    Ok(response)
}

/// Self-contained `/api/v1/draft/*` router merged into `aios-server`.
pub fn router(provider: DraftProjectProvider) -> Router {
    Router::new()
        .route("/api/v1/draft/sheets", get(draft_sheets_list))
        .route("/api/v1/draft/sheets/{refno}", get(draft_sheet_detail))
        .route("/api/v1/draft/sheets/{refno}/svg", get(draft_sheet_svg))
        .route(
            "/api/v1/draft/sheets/{refno}/thumbnail",
            get(draft_sheet_thumbnail),
        )
        .with_state(provider)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use tower::ServiceExt;

    #[test]
    fn parse_draft_refno_accepts_slash_and_underscore_and_rejects_bad_inputs() {
        assert_eq!(
            parse_draft_refno("2013287971/14844").unwrap(),
            RefNo::new(2013287971, 14844)
        );
        assert_eq!(
            parse_draft_refno(" =2013287971_14844 ").unwrap(),
            RefNo::new(2013287971, 14844)
        );
        assert!(parse_draft_refno("0/14844").is_err());
        assert!(parse_draft_refno("2013287971").is_err());
        assert!(parse_draft_refno("abc/123").is_err());
        assert!(parse_draft_refno("1/2/3").is_err());
    }

    fn write_stub_pack(dir: &Path, id: &str, with_padd: bool) {
        let bin_dir = dir.join("binaries");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::write(bin_dir.join("attlib.dat"), b"stub").unwrap();
        std::fs::write(bin_dir.join("desvir.dat"), b"stub").unwrap();
        let padd_entry = if with_padd {
            std::fs::write(bin_dir.join("padvir.dat"), b"stub").unwrap();
            r#", "PADD": "padvir.dat""#
        } else {
            ""
        };
        let manifest = format!(
            r#"{{
  "schema": "e3d-io-schema-pack/v1",
  "version": {{ "id": "{id}", "display": "{id}" }},
  "binaries": {{
    "attlib": "attlib.dat",
    "templates": {{ "DESI": "desvir.dat"{padd_entry} }}
  }}
}}"#
        );
        std::fs::write(dir.join("manifest.json"), manifest).unwrap();
    }

    #[test]
    fn resolve_schema_dir_requires_padd_canonicalizes_hint_and_respects_root_order() {
        let tmp = tempfile::tempdir().unwrap();
        let env_schema = tmp.path().join("env_schema");
        let site_root = tmp.path().join("site");
        let exe_path = site_root.join("bin").join("aios-database.exe");
        let site_schema = site_root.join("schema");
        let bundled = tmp.path().join("bundled_schema");

        write_stub_pack(&env_schema.join("e3d31"), "e3d31", true);
        write_stub_pack(&site_schema.join("e3d210"), "e3d210", false);
        write_stub_pack(&site_schema.join("e3d31"), "e3d31", true);
        write_stub_pack(&bundled.join("e3d31"), "e3d31", true);

        // e3d210 lacks PADD, so hint="e3d210" must fall back to PADD-capable e3d31.
        let resolved_210 = resolve_schema_dir_from_roots(
            &[site_schema.clone(), bundled.clone()],
            Some("e3d210"),
        );
        assert_eq!(resolved_210.as_deref(), Some(site_schema.join("e3d31").as_path()));

        // Uppercase or invalid hints normalize safely via version_by_id or fall back to e3d31.
        assert_eq!(
            resolve_schema_dir_from_roots(&[site_schema.clone()], Some(" E3D31 ")).as_deref(),
            Some(site_schema.join("e3d31").as_path())
        );
        assert_eq!(
            resolve_schema_dir_from_roots(&[site_schema.clone()], Some("3.1")).as_deref(),
            Some(site_schema.join("e3d31").as_path())
        );

        // Direct pack path in roots (e.g. AIOS_E3D_SCHEMA_ROOT=/.../e3d31) also resolves.
        let direct_pack = env_schema.join("e3d31");
        assert_eq!(
            resolve_schema_dir_from_roots(&[direct_pack.clone()], None).as_deref(),
            Some(direct_pack.as_path())
        );

        // Priority order: non-empty env_root overrides exe-adjacent site/schema and bundled.
        assert_eq!(
            detect_e3d_schema_dir_with(
                Some(env_schema.as_os_str()),
                Some(&exe_path),
                bundled.clone(),
                None,
            ),
            env_schema.join("e3d31")
        );
        // Empty env_root falls through to <site>/bin/../schema before bundled.
        assert_eq!(
            detect_e3d_schema_dir_with(
                Some(std::ffi::OsStr::new("")),
                Some(&exe_path),
                bundled,
                Some("e3d210"),
            ),
            site_schema.join("e3d31")
        );
    }

    #[tokio::test]
    async fn draft_router_returns_empty_notice_when_no_padd_db_and_validates_refno() {
        let tmp = tempfile::tempdir().unwrap();
        let app = router(DraftProjectProvider::with_paths(
            "EmptyProject".into(),
            "ALL".into(),
            ProjectPaths {
                db_dirs: vec![tmp.path().to_path_buf()],
                schema_dir: detect_e3d_schema_dir(Some("e3d31")),
                ..Default::default()
            },
        ));

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/draft/sheets")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["total"], 0);
        assert!(json["notice"].as_str().is_some());

        let bad_resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/draft/sheets/not-a-refno")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn draft_router_serves_real_ams_sheets_detail_and_svg() {
        let ams_db = Path::new(r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000");
        if !ams_db.is_dir() {
            return;
        }
        let app = router(DraftProjectProvider::with_paths(
            "AvevaMarineSample".into(),
            "ALL".into(),
            ProjectPaths {
                db_dirs: vec![ams_db.to_path_buf()],
                pic_dirs: vec![PathBuf::from(
                    r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\amspic",
                )],
                schema_dir: detect_e3d_schema_dir(Some("e3d31")),
                ..Default::default()
            },
        ));

        let list_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/draft/sheets")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(list_resp.status(), StatusCode::OK);
        let list_bytes = to_bytes(list_resp.into_body(), usize::MAX).await.unwrap();
        let list_json: serde_json::Value = serde_json::from_slice(&list_bytes).unwrap();
        assert_eq!(list_json["total"], 702);

        let detail_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/draft/sheets/2013287971_14844?theme=cad_dark")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(detail_resp.status(), StatusCode::OK);
        let detail_bytes = to_bytes(detail_resp.into_body(), usize::MAX).await.unwrap();
        let detail_json: serde_json::Value = serde_json::from_slice(&detail_bytes).unwrap();
        assert_eq!(detail_json["refno"], "2013287971/14844");
        assert!(detail_json["svg"].as_str().unwrap().contains("R25"));
        assert!(!detail_json["layers"].as_array().unwrap().is_empty());

        let svg_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/draft/sheets/2013287971_14844/svg?theme=light")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(svg_resp.status(), StatusCode::OK);
        assert_eq!(
            svg_resp.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/svg+xml; charset=utf-8"
        );
        assert_eq!(
            svg_resp
                .headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .unwrap(),
            "nosniff"
        );
        assert!(svg_resp.headers().contains_key(header::CONTENT_SECURITY_POLICY));

        let missing_resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/draft/sheets/999999_999999")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(missing_resp.status(), StatusCode::NOT_FOUND);
    }
}
