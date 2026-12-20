//! 端到端路由测试：起一个假 DTK，走真实 HTTP，不 mock reqwest。

use std::path::PathBuf;
use std::time::Duration;

use axum::body::Body;
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use clipkeep_gateway::config::{Config, DeliveryMode};
use clipkeep_gateway::{build_router, AppState};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

/// 假 DTK：解析返回带 media 的内容信封，任务查询返回同名内容。
async fn spawn_stub_dtk() -> String {
    let app = Router::new()
        .route(
            "/api/v1/parse",
            post(|Json(body): Json<Value>| async move {
                Json(json!({
                    "success": true,
                    "data": {
                        "content_id": "7316684387616099599",
                        "kind": "video",
                        "title": format!("stub {}", body["url"].as_str().unwrap_or("")),
                        "raw": { "video": { "bit_rate": [] } },
                        "media": {
                            "video": { "url": "https://v.douyin.com/x.mp4" },
                            // 故意乱序，并混入一条码率更高的水印流：网关应先剔除水印再排序。
                            "streams": [
                                { "width": 720, "height": 1280, "bitrate": 800_000, "watermark": false },
                                { "width": 1080, "height": 1920, "bitrate": 1_200_000, "watermark": false },
                                { "width": 1080, "height": 1920, "bitrate": 2_000_000, "watermark": false },
                                { "width": 720, "height": 1280, "bitrate": 9_000_000, "watermark": true }
                            ]
                        }
                    }
                }))
            }),
        )
        .route(
            "/api/v1/tasks/{id}",
            get(|| async {
                Json(json!({
                    "success": true,
                    "data": {
                        "content_id": "1",
                        "raw": { "video": { "bit_rate": [] } },
                        "media": { "streams": [
                            { "width": 720, "height": 1280, "bitrate": 700_000 },
                            { "width": 1080, "height": 1920, "bitrate": 3_000_000 },
                            { "width": 1080, "height": 1920, "bitrate": 1_000_000 }
                        ] }
                    }
                }))
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind stub");
    let addr = listener.local_addr().expect("stub addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

fn test_config(dtk_base: String) -> Config {
    Config {
        bind: "127.0.0.1:0".parse().expect("bind"),
        dtk_base,
        dtk_key: "test-key".into(),
        site_token: "test-token".into(),
        shortcut_token: Some("test-shortcut-token".into()),
        sign_secret: "test-secret".into(),
        allowed_hosts: vec!["douyin.com".into()],
        static_dir: PathBuf::from(tempfile::tempdir().expect("tempdir").path()),
        // 用固定路径：TempDir 在这里会被立即 drop，目录随即消失。
        bundle_tmp: PathBuf::from("./tmp-test"),
        delivery: DeliveryMode::Redirect,
        parse_rate_per_min: 1000,
        session_ttl: Duration::from_secs(3600),
        trust_proxy: false,
        cookie_secure: false,
        dtk_timeout: Duration::from_secs(10),
    }
}

async fn build_app() -> Router {
    let base = spawn_stub_dtk().await;
    let state = AppState::new(test_config(base)).expect("state");
    build_router(state)
}

async fn call(app: &Router, request: Request<Body>) -> (StatusCode, HeaderMap, String) {
    let response = app.clone().oneshot(request).await.expect("request");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    (status, headers, String::from_utf8_lossy(&bytes).to_string())
}

async fn login(app: &Router) -> String {
    let request = Request::builder()
        .method("POST")
        .uri("/api/session")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "token": "test-token" }).to_string()))
        .expect("login request");

    let (status, headers, _) = call(app, request).await;
    assert_eq!(status, StatusCode::OK, "口令正确时应登录成功");
    let cookie = headers
        .get(header::SET_COOKIE)
        .expect("Set-Cookie")
        .to_str()
        .expect("cookie str");
    cookie.split(';').next().expect("cookie pair").to_string()
}

fn parse_request(token: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/api/parse")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(cookie) = token {
        builder = builder.header(header::COOKIE, cookie);
    }
    builder
        .body(Body::from(
            json!({ "url": "https://v.douyin.com/abc123/" }).to_string(),
        ))
        .expect("parse request")
}

#[tokio::test]
async fn healthz_is_public() {
    let app = build_app().await;
    let request = Request::builder()
        .uri("/healthz")
        .body(Body::empty())
        .expect("request");
    let (status, _, body) = call(&app, request).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("\"ok\":true"));
}

#[tokio::test]
async fn parse_requires_session() {
    let app = build_app().await;
    let (status, _, body) = call(&app, parse_request(None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(body.contains("口令"));
}

#[tokio::test]
async fn wrong_token_is_rejected() {
    let app = build_app().await;
    let request = Request::builder()
        .method("POST")
        .uri("/api/session")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "token": "nope" }).to_string()))
        .expect("request");
    let (status, _, _) = call(&app, request).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn parse_passes_envelope_through() {
    let app = build_app().await;
    let cookie = login(&app).await;

    let (status, _, body) = call(&app, parse_request(Some(&cookie))).await;
    assert_eq!(status, StatusCode::OK);

    let value: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(value["success"], json!(true));
    // 原样透传：content_id 必须还在 data 里，前端 mapper 才认得。
    assert_eq!(value["data"]["content_id"], json!("7316684387616099599"));
    assert!(value["data"]["media"].is_object());
    // Web 入口维持原样，raw 仍返回（快捷指令入口才裁掉）。
    assert!(value["data"]["raw"].is_object());
}

fn stream_values(body: &str, key: &str) -> Vec<i64> {
    let value: Value = serde_json::from_str(body).expect("json");
    value["data"]["media"]["streams"]
        .as_array()
        .expect("streams")
        .iter()
        .map(|stream| stream[key].as_i64().expect("integer stream field"))
        .collect()
}

#[tokio::test]
async fn parse_returns_streams_sorted_by_quality_then_bitrate() {
    let app = build_app().await;
    let cookie = login(&app).await;

    let (status, _, body) = call(&app, parse_request(Some(&cookie))).await;
    assert_eq!(status, StatusCode::OK);

    // 1080P 按码率 2M > 1.2M；720P 800k；码率 9M 的 720P 水印流已剔除。
    assert_eq!(stream_values(&body, "width"), vec![1080, 1080, 720]);
    assert_eq!(
        stream_values(&body, "bitrate"),
        vec![2_000_000, 1_200_000, 800_000]
    );
}

#[tokio::test]
async fn task_result_is_finalized_and_sorted_too() {
    let app = build_app().await;
    let cookie = login(&app).await;

    let request = Request::builder()
        .uri("/api/tasks/abc123")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .expect("task request");
    let (status, _, body) = call(&app, request).await;
    assert_eq!(status, StatusCode::OK);

    // 直接查任务也必须经过 finalize，不能返回上游的乱序 streams。
    assert_eq!(
        stream_values(&body, "bitrate"),
        vec![3_000_000, 1_000_000, 700_000]
    );
    assert_eq!(stream_values(&body, "width"), vec![1080, 1080, 720]);
}

fn shortcut_parse_request(token: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/api/shortcut/parse")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        builder = builder.header("x-clipkeep-token", token);
    }
    builder
        .body(Body::from(
            json!({ "url": "7.68 分享文案 https://v.douyin.com/abc123/ 复制打开" }).to_string(),
        ))
        .expect("shortcut parse request")
}

#[tokio::test]
async fn shortcut_parse_requires_its_own_token_not_a_cookie() {
    let app = build_app().await;

    let (status, _, body) = call(&app, shortcut_parse_request(None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(body.contains("快捷指令令牌"));

    let (status, _, _) = call(&app, shortcut_parse_request(Some("wrong-token"))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // 浏览器 cookie 不能替代快捷指令 token。
    let cookie = login(&app).await;
    let request = Request::builder()
        .method("POST")
        .uri("/api/shortcut/parse")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, &cookie)
        .body(Body::from(
            json!({ "url": "https://v.douyin.com/abc123/" }).to_string(),
        ))
        .expect("cookie-only shortcut request");
    let (status, _, _) = call(&app, request).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn shortcut_parse_returns_sorted_lean_envelope_without_cookie() {
    let app = build_app().await;
    let (status, _, body) = call(&app, shortcut_parse_request(Some("test-shortcut-token"))).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let value: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(value["success"], json!(true));
    assert_eq!(value["data"]["content_id"], json!("7316684387616099599"));
    assert!(value["data"].get("raw").is_none(), "快捷指令不需要 raw");
    assert_eq!(stream_values(&body, "width"), vec![1080, 1080, 720]);
    assert_eq!(
        stream_values(&body, "bitrate"),
        vec![2_000_000, 1_200_000, 800_000]
    );
}

#[tokio::test]
async fn shortcut_task_returns_sorted_lean_envelope_with_token() {
    let app = build_app().await;
    let request = Request::builder()
        .uri("/api/shortcut/tasks/abc123")
        .header("x-clipkeep-token", "test-shortcut-token")
        .body(Body::empty())
        .expect("shortcut task request");
    let (status, _, body) = call(&app, request).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let value: Value = serde_json::from_str(&body).expect("json");
    assert!(value["data"].get("raw").is_none());
    assert_eq!(
        stream_values(&body, "bitrate"),
        vec![3_000_000, 1_000_000, 700_000]
    );

    let wrong = Request::builder()
        .uri("/api/shortcut/tasks/abc123")
        .header("x-clipkeep-token", "wrong-token")
        .body(Body::empty())
        .expect("wrong shortcut task request");
    let (status, _, _) = call(&app, wrong).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn shortcut_routes_are_disabled_when_token_is_not_configured() {
    let base = spawn_stub_dtk().await;
    let mut config = test_config(base);
    config.shortcut_token = None;
    let app = build_router(AppState::new(config).expect("state"));

    let (status, _, body) = call(&app, shortcut_parse_request(Some("any-token"))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.contains("未启用"));
}

#[tokio::test]
async fn parse_v1_alias_works() {
    // Flutter 端 DtkClient 直连 DTK 时打的是 /api/v1/parse，
    // web 上经网关必须命中同一套逻辑，否则会落到静态回退返回 HTML。
    let app = build_app().await;
    let cookie = login(&app).await;

    let request = Request::builder()
        .method("POST")
        .uri("/api/v1/parse")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, &cookie)
        .body(Body::from(
            json!({ "url": "https://v.douyin.com/abc123/" }).to_string(),
        ))
        .expect("request");

    let (status, _, body) = call(&app, request).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("content_id"));
}

#[tokio::test]
async fn parse_rejects_non_douyin() {
    let app = build_app().await;
    let cookie = login(&app).await;

    let request = Request::builder()
        .method("POST")
        .uri("/api/parse")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, &cookie)
        .body(Body::from(
            json!({ "url": "https://example.com/video/1" }).to_string(),
        ))
        .expect("request");

    let (status, _, body) = call(&app, request).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("抖音"));
}

#[tokio::test]
async fn download_redirects_to_cdn() {
    let app = build_app().await;
    let cookie = login(&app).await;

    let request = Request::builder()
        .uri("/dl?u=https%3A%2F%2Fv.douyin.com%2Fx.mp4&n=a.mp4")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .expect("request");

    let (status, headers, _) = call(&app, request).await;
    assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(
        headers
            .get(header::LOCATION)
            .and_then(|value| value.to_str().ok()),
        Some("https://v.douyin.com/x.mp4")
    );
}

#[tokio::test]
async fn download_rejects_foreign_host() {
    let app = build_app().await;
    let cookie = login(&app).await;

    let request = Request::builder()
        .uri("/dl?u=https%3A%2F%2Fevil.example%2Fx.mp4")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .expect("request");

    let (status, _, body) = call(&app, request).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("域名"));
}

#[tokio::test]
async fn download_requires_session() {
    let app = build_app().await;
    let request = Request::builder()
        .uri("/dl?u=https%3A%2F%2Fv.douyin.com%2Fx.mp4")
        .body(Body::empty())
        .expect("request");

    let (status, _, _) = call(&app, request).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn image_rejects_foreign_host() {
    let app = build_app().await;
    let cookie = login(&app).await;

    let request = Request::builder()
        .uri("/img?u=https%3A%2F%2Fevil.example%2Fa.jpg")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .expect("request");

    let (status, _, body) = call(&app, request).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("域名"));
}

#[tokio::test]
async fn image_requires_session() {
    let app = build_app().await;
    let request = Request::builder()
        .uri("/img?u=https%3A%2F%2Fp3.douyinpic.com%2Fa.jpg")
        .body(Body::empty())
        .expect("request");

    let (status, _, _) = call(&app, request).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// 假图床：`/ok.jpg` 回 octet-stream 的 JPEG 头（要靠文件头判断），
/// `/deny.jpg` 回 403，`/page.jpg` 回 HTML（防盗链页面）。
async fn spawn_stub_cdn() -> String {
    let app = Router::new()
        .route(
            "/ok.jpg",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "application/octet-stream")],
                    vec![0xFFu8, 0xD8, 0xFF, 0xE0, 1, 2, 3],
                )
            }),
        )
        .route("/deny.jpg", get(|| async { (StatusCode::FORBIDDEN, "no") }))
        .route(
            "/page.jpg",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/html")],
                    "<html>blocked</html>",
                )
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind cdn");
    let addr = listener.local_addr().expect("cdn addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

async fn build_app_with_cdn_allowed() -> Router {
    let base = spawn_stub_dtk().await;
    let mut config = test_config(base);
    config.allowed_hosts = vec!["127.0.0.1".into()];
    build_router(AppState::new(config).expect("state"))
}

#[tokio::test]
async fn image_is_served_inline_with_sniffed_type() {
    let cdn = spawn_stub_cdn().await;
    let app = build_app_with_cdn_allowed().await;
    let cookie = login(&app).await;

    let uri = format!(
        "/img?u={}",
        format!("{cdn}/ok.jpg")
            .replace(':', "%3A")
            .replace('/', "%2F")
    );
    let request = Request::builder()
        .uri(uri)
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .expect("request");

    let (status, headers, _) = call(&app, request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("image/jpeg")
    );
    // 要内联显示，绝不能带 attachment。
    assert!(headers.get(header::CONTENT_DISPOSITION).is_none());
}

#[tokio::test]
async fn image_rejects_non_image_and_upstream_errors() {
    let cdn = spawn_stub_cdn().await;
    let app = build_app_with_cdn_allowed().await;
    let cookie = login(&app).await;

    for (path, expected) in [
        ("page.jpg", StatusCode::BAD_GATEWAY),
        ("deny.jpg", StatusCode::BAD_GATEWAY),
    ] {
        let uri = format!(
            "/img?u={}",
            format!("{cdn}/{path}")
                .replace(':', "%3A")
                .replace('/', "%2F")
        );
        let request = Request::builder()
            .uri(uri)
            .header(header::COOKIE, &cookie)
            .body(Body::empty())
            .expect("request");
        let (status, _, _) = call(&app, request).await;
        assert_eq!(status, expected, "{path}");
    }
}

#[tokio::test]
async fn session_status_reflects_cookie() {
    let app = build_app().await;

    let anonymous = Request::builder()
        .uri("/api/session")
        .body(Body::empty())
        .expect("request");
    let (status, _, body) = call(&app, anonymous).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("\"authenticated\":false"));

    let cookie = login(&app).await;
    let authed = Request::builder()
        .uri("/api/session")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .expect("request");
    let (_, _, body) = call(&app, authed).await;
    assert!(body.contains("\"authenticated\":true"));
}
