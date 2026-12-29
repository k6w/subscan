use askama::Template;
use axum::body::Body;
use axum::extract::{Path, Query as QueryParams, State};
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use serde::Deserialize;

use subscan_normalize::{canonicalize, split};

const STYLE_CSS: &str = include_str!("../assets/style.css");
const APP_JS: &str = include_str!("../assets/app.js");
const FAVICON_SVG: &str = include_str!("../assets/favicon.svg");

macro_rules! fonts {
    ($($name:literal),* $(,)?) => {
        &[$(($name, include_bytes!(concat!("../assets/fonts/", $name)))),*]
    };
}

/// Self-hosted faces, compiled in; licences are in assets/fonts.
const FONTS: &[(&str, &[u8])] = fonts!["inter.woff2", "geist-mono.woff2"];

/// City lights at night, NASA Earth Observatory; see assets/fonts/LICENSES.md.
const EARTH: &[u8] = include_bytes!("../assets/earth.jpg");
/// The results page, shown on the 3D slab of the landing page.
const APP_SHOT: &[u8] = include_bytes!("../assets/app.webp");
/// The slab's second screen: a terminal and an AI agent.
const TOOLS_SHOT: &[u8] = include_bytes!("../assets/tools.webp");
/// The icons of the services in the speed comparison, side by side.
const RIVALS: &[u8] = include_bytes!("../assets/rivals.webp");

#[derive(Template)]
#[template(path = "landing.html")]
pub struct LandingTemplate {
    pub total_records: String,
    pub unique_names: String,
}

#[derive(Template)]
#[template(path = "search.html")]
pub struct SearchTemplate {
    pub query: String,
    pub urlencoded_query: String,
    pub urlencoded_apex: String,
    pub apex: String,
    pub names: Option<Vec<String>>,
    pub total: String,
    pub page: u64,
    pub total_pages: u64,
    pub error: Option<String>,
}

#[derive(Template)]
#[template(path = "docs.html")]
pub struct DocsTemplate;

#[derive(Template)]
#[template(path = "404.html")]
pub struct NotFoundTemplate;

/// 5200 -> 5,200
fn group_thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Changes whenever a stylesheet or script does, so a browser never pairs a new
/// page with old assets. FNV-1a over the embedded files.
pub(crate) fn version() -> &'static str {
    static VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    VERSION.get_or_init(|| {
        let bytes = [STYLE_CSS, APP_JS].into_iter().flat_map(str::bytes);
        let hash = bytes.fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        });
        format!("{hash:016x}")
    })
}

fn render<T: Template>(t: &T) -> Response {
    match t.render() {
        Ok(body) => Html(body).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "template render failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "render error\n").into_response()
        }
    }
}

pub async fn landing(State(state): State<std::sync::Arc<crate::state::AppState>>) -> Response {
    let unique = *state.unique_names.read().unwrap();
    render(&LandingTemplate {
        total_records: group_thousands(state.index.total_index_records() as u64),
        unique_names: match unique {
            Some(n) => format!("~{} unique subdomains", group_thousands(n)),
            None => "and growing".to_string(),
        },
    })
}

#[derive(Deserialize)]
pub struct SearchPageParams {
    pub q: Option<String>,
    pub page: Option<u64>,
}

const PER_PAGE: usize = 100;
const MAX_PAGE: u64 = 10_000;

pub async fn search_page(
    State(state): State<std::sync::Arc<crate::state::AppState>>,
    QueryParams(params): QueryParams<SearchPageParams>,
) -> Response {
    let Some(raw) = params.q.as_deref().map(str::trim).filter(|q| !q.is_empty()) else {
        return axum::response::Redirect::temporary("/").into_response();
    };

    let query = raw.to_string();
    let urlencoded_query = urlencode(raw);

    let template = match canonicalize(raw) {
        Err(e) => SearchTemplate {
            query,
            urlencoded_query,
            urlencoded_apex: String::new(),
            apex: String::new(),
            names: None,
            total: "0".to_string(),
            page: 1,
            total_pages: 1,
            error: Some(format!("invalid domain: {e}")),
        },
        Ok(candidate) => match split(&candidate) {
            None => SearchTemplate {
                query,
                urlencoded_query,
                urlencoded_apex: String::new(),
                apex: String::new(),
                names: None,
                total: "0".to_string(),
                page: 1,
                total_pages: 1,
                error: Some("that suffix isn't a known public suffix".to_string()),
            },
            Some(s) if s.subdomain.is_some() => SearchTemplate {
                query,
                urlencoded_query,
                urlencoded_apex: String::new(),
                apex: String::new(),
                names: None,
                total: "0".to_string(),
                page: 1,
                total_pages: 1,
                error: Some(format!(
                    "'{}' is a subdomain — search its apex '{}' instead",
                    candidate.as_str(),
                    s.apex
                )),
            },
            Some(s) => {
                let apex = s.apex;
                let names = state.index.lookup(&apex).ok().flatten().unwrap_or_default();
                let total = names.len();
                let total_pages = total.div_ceil(PER_PAGE).max(1) as u64;

                let page = params.page.unwrap_or(1).clamp(1, total_pages.min(MAX_PAGE));
                let start = ((page - 1) as usize) * PER_PAGE;
                let end = (start + PER_PAGE).min(total);

                SearchTemplate {
                    query,
                    urlencoded_query,
                    urlencoded_apex: urlencode(&apex),
                    apex,
                    names: Some(names[start..end].to_vec()),
                    total: group_thousands(total as u64),
                    page,
                    total_pages,
                    error: None,
                }
            }
        },
    };

    render(&template)
}

/// The app with no domain open: saved domains, kept in the browser.
pub async fn app_page() -> Response {
    render(&SearchTemplate {
        query: String::new(),
        urlencoded_query: String::new(),
        urlencoded_apex: String::new(),
        apex: String::new(),
        names: None,
        total: "0".to_string(),
        page: 1,
        total_pages: 1,
        error: None,
    })
}

pub async fn docs_page() -> Response {
    render(&DocsTemplate)
}

pub async fn not_found() -> Response {
    let mut resp = render(&NotFoundTemplate);
    *resp.status_mut() = StatusCode::NOT_FOUND;
    resp
}

pub async fn robots() -> Response {
    (
        [(header::CONTENT_TYPE, "text/plain")],
        "User-agent: *\nAllow: /\nDisallow: /v1/\n",
    )
        .into_response()
}

pub async fn style_css() -> Response {
    static_response(STYLE_CSS, "text/css; charset=utf-8")
}

pub async fn app_js() -> Response {
    static_response(APP_JS, "text/javascript; charset=utf-8")
}

pub async fn favicon() -> Response {
    static_response(FAVICON_SVG, "image/svg+xml")
}

fn image(bytes: &'static [u8], kind: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
        ],
        bytes,
    )
        .into_response()
}

pub async fn earth() -> Response {
    image(EARTH, "image/jpeg")
}

pub async fn app_shot() -> Response {
    image(APP_SHOT, "image/webp")
}

pub async fn tools_shot() -> Response {
    image(TOOLS_SHOT, "image/webp")
}

pub async fn rivals() -> Response {
    image(RIVALS, "image/webp")
}

pub async fn font(Path(file): Path<String>) -> Response {
    match FONTS.iter().find(|(name, _)| *name == file) {
        Some((_, bytes)) => (
            [
                (header::CONTENT_TYPE, "font/woff2"),
                (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
            ],
            *bytes,
        )
            .into_response(),
        None => not_found().await,
    }
}

fn static_response(body: &'static str, content_type: &'static str) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "public, max-age=3600")
        .body(Body::from(body))
        .unwrap()
}

/// Minimal percent-encoding for query-string safety.
pub fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}
