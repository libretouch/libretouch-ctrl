//! The router end to end against in-memory daemons.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tower::ServiceExt as _;

use crate::api::{self, AppState, COOKIE, CSRF_HEADER, CSRF_VALUE};
use crate::clients::tests::scratch;
use crate::clients::{ClientKind, ClientStore};
use crate::ports::Outcome;
use crate::ports::fake::{FakeDevice, FakePlayer};

struct Harness {
    app: Router,
    device: Arc<FakeDevice>,
    player: Arc<FakePlayer>,
    clients: ClientStore,
    token: String,
}

impl Harness {
    fn new(name: &str) -> Self {
        let device = Arc::new(FakeDevice::default());
        let player = Arc::new(FakePlayer::default());
        let clients = ClientStore::open(&scratch(name), None).unwrap();
        let token = clients.issue("Test", ClientKind::App).unwrap().token;
        let state = AppState::new(
            device.clone(),
            player.clone(),
            clients.clone(),
            "AB:CD".into(),
            None,
        );
        Self {
            app: api::router(state),
            device,
            player,
            clients,
            token,
        }
    }

    async fn send(&self, request: Request<Body>) -> (StatusCode, axum::http::HeaderMap, Value) {
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        };
        (status, headers, value)
    }

    fn request(&self, method: Method, path: &str, body: Option<Value>) -> Request<Body> {
        let builder = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token));
        match body {
            Some(body) => builder
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
            None => builder.body(Body::empty()).unwrap(),
        }
    }

    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let (status, _, value) = self.send(self.request(method, path, body)).await;
        (status, value)
    }
}

fn open(method: Method, path: &str, body: Option<Value>) -> Request<Body> {
    let builder = Request::builder().method(method).uri(path);
    match body {
        Some(body) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    }
}

async fn settle() {
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn the_device_resource_is_open_and_everything_else_needs_a_credential() {
    let h = Harness::new("http-open");
    let (status, headers, body) = h.send(open(Method::GET, "/api/v1/device", None)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["name"], "Kitchen");
    assert_eq!(body["api_version"], 1);
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");

    let (status, headers, body) = h.send(open(Method::GET, "/api/v1/volume", None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["type"], "authentication_required");
    assert_eq!(headers[header::CONTENT_TYPE], "application/problem+json");

    let wrong = Request::builder()
        .uri("/api/v1/volume")
        .header(header::AUTHORIZATION, "Bearer AAAA")
        .body(Body::empty())
        .unwrap();
    assert_eq!(h.send(wrong).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(
        h.call(Method::GET, "/api/v1/volume", None).await.0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn volume_and_bass_are_validated_and_return_the_new_state() {
    let h = Harness::new("http-volume");
    let (status, body) = h
        .call(Method::PATCH, "/api/v1/volume", Some(json!({"level": 55})))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"level": 55, "muted": false}));
    let (status, body) = h
        .call(Method::PATCH, "/api/v1/volume", Some(json!({"level": 101})))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["type"], "invalid_value");
    let (status, body) = h
        .call(Method::PATCH, "/api/v1/volume", Some(json!({"loud": true})))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, body) = h
        .call(Method::PATCH, "/api/v1/sound", Some(json!({"bass": -4})))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"bass": -4}));
    assert_eq!(*h.player.bass.lock().unwrap(), -4);
    let (status, _) = h
        .call(Method::PATCH, "/api/v1/sound", Some(json!({"bass": -10})))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn transport_seek_and_sources() {
    let h = Harness::new("http-transport");
    assert_eq!(
        h.call(Method::POST, "/api/v1/playback/next", None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        h.call(Method::POST, "/api/v1/playback/rewind", None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        h.call(
            Method::POST,
            "/api/v1/playback/seek",
            Some(json!({"position_ms": 1000}))
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        h.player.transports.lock().unwrap().clone(),
        vec![crate::ports::Transport::Next]
    );
    assert_eq!(
        h.call(Method::POST, "/api/v1/sources/bluetooth/activate", None)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    let (_, sources) = h.call(Method::GET, "/api/v1/sources", None).await;
    assert_eq!(sources[1]["active"], true);
    assert_eq!(sources[1]["can_next"], true);
    assert_eq!(sources[0]["can_next"], false);
    assert_eq!(sources[0]["can_previous"], false);
    assert_eq!(sources[0]["can_seek"], false);
    assert_eq!(
        h.call(Method::POST, "/api/v1/sources/nope/activate", None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let (status, body) = h
        .call(Method::GET, "/api/v1/sources/aux/search?q=", None)
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(
        h.call(
            Method::POST,
            "/api/v1/sources/aux/items/play",
            Some(json!({"item_id": "x"}))
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
}

#[tokio::test]
async fn wifi_networks_are_listed_joined_and_forgotten() {
    let h = Harness::new("http-wifi");
    let (status, body) = h.call(Method::GET, "/api/v1/wifi", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "disconnected");
    let (_, body) = h.call(Method::GET, "/api/v1/wifi/networks", None).await;
    assert_eq!(body[0]["ssid"], "Home");

    let connect = "/api/v1/wifi/connect";
    let wrong = json!({"ssid": "Home", "password": "wrong horse"});
    let (status, body) = h.call(Method::POST, connect, Some(wrong)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["detail"], "the password is wrong");
    let right = json!({"ssid": "Home", "password": "correct horse"});
    let (status, _) = h.call(Method::POST, connect, Some(right)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let country = Some(json!({"country": "DE"}));
    let (_, body) = h.call(Method::PATCH, "/api/v1/wifi", country).await;
    assert_eq!(body["country"], "DE");
    assert_eq!(body["ssid"], "Home");
    let (status, _) = h
        .call(Method::DELETE, "/api/v1/wifi/networks/Home", None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn items_are_added_changed_and_removed() {
    let h = Harness::new("http-items");
    let items = "/api/v1/sources/radio/items";
    for body in [
        json!({"path": "/my", "item_id": "rb:1"}),
        json!({"path": "/my", "title": "Mine", "url": "http://a.example/"}),
    ] {
        let (status, body) = h.call(Method::POST, items, Some(body)).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(body["id"], "my:1");
    }
    for body in [
        json!({"path": "/my"}),
        json!({"path": "/my", "title": "No address"}),
        json!({"path": "/my", "item_id": "rb:1", "title": "Both", "url": "http://a.example/"}),
    ] {
        let (status, _) = h.call(Method::POST, items, Some(body)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    }

    let one = "/api/v1/sources/radio/items/my%3A1?path=%2Fmy";
    let rename = Some(json!({"title": "Ours"}));
    assert_eq!(
        h.call(Method::PATCH, one, rename).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        h.call(Method::PATCH, one, Some(json!({"title": " "})))
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        h.call(Method::DELETE, one, None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        h.call(
            Method::DELETE,
            "/api/v1/sources/radio/items/x?path=%2Fmy",
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let edits = h.player.edits.lock().unwrap().clone();
    assert_eq!(edits.len(), 4);
    assert!(edits[2].starts_with("update radio /my my:1"));
    assert_eq!(edits[3], "remove radio /my my:1");
}

#[tokio::test]
async fn presets_are_assigned_activated_and_cleared() {
    let h = Harness::new("http-presets");
    let picture = crate::artwork::path("http://a/b.png").unwrap();
    let (status, body) = h
        .call(
            Method::PUT,
            "/api/v1/presets/2",
            Some(json!({
                "source_id": "radio", "item_id": "a", "title": "Jazz", "artwork_url": picture
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["title"], "Jazz");
    assert_eq!(body["availability"], "available");
    assert_eq!(body["artwork_url"], picture);
    // A picture that did not come from the device is left out.
    let (status, body) = h
        .call(
            Method::PUT,
            "/api/v1/presets/3",
            Some(json!({"source_id": "radio", "item_id": "a", "artwork_url": "http://a/b.png"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["artwork_url"].is_null());
    // One that has none shows what kind of source it is from.
    let (_, body) = h
        .call(
            Method::PUT,
            "/api/v1/presets/4",
            Some(json!({"source_id": "bluetooth", "item_id": "a"})),
        )
        .await;
    let (_, sources) = h.call(Method::GET, "/api/v1/sources", None).await;
    let logo = sources[1]["artwork_url"].as_str().unwrap();
    assert_eq!(body["artwork_url"], logo);
    let (status, headers, _) = h.send(h.request(Method::GET, logo, None)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "image/svg+xml");
    assert_eq!(
        h.call(Method::POST, "/api/v1/presets/2/activate", None)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        h.call(Method::DELETE, "/api/v1/presets/2", None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        h.call(Method::POST, "/api/v1/presets/2/activate", None)
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        h.call(Method::DELETE, "/api/v1/presets/7", None).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn presets_change_places() {
    let h = Harness::new("http-preset-swap");
    let preset = json!({"source_id": "radio", "item_id": "a"});
    h.call(Method::PUT, "/api/v1/presets/2", Some(preset)).await;
    let swap = async |path: &str, with: u8| {
        h.call(Method::POST, path, Some(json!({ "with": with })))
            .await
            .0
    };
    assert_eq!(
        swap("/api/v1/presets/2/swap", 5).await,
        StatusCode::NO_CONTENT
    );
    let (_, presets) = h.call(Method::GET, "/api/v1/presets", None).await;
    assert_eq!(presets[1]["availability"], "empty");
    assert_eq!(presets[4]["item_id"], "a");
    assert_eq!(presets[4]["slot"], 5);
    for (path, with) in [("/api/v1/presets/2/swap", 7), ("/api/v1/presets/0/swap", 1)] {
        assert_eq!(swap(path, with).await, StatusCode::NOT_FOUND);
    }
}

#[tokio::test]
async fn what_is_playing_names_the_item_a_preset_takes() {
    let h = Harness::new("http-playing-item");
    let (status, body) = h.call(Method::GET, "/api/v1/playback", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["track"]["id"], "song-1");
}

#[tokio::test]
async fn power_name_and_bluetooth() {
    let h = Harness::new("http-device");
    let (status, body) = h
        .call(
            Method::PUT,
            "/api/v1/power",
            Some(json!({"mode": "standby"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["mode"], "standby");
    assert_eq!(
        h.call(
            Method::PUT,
            "/api/v1/power",
            Some(json!({"mode": "starting"}))
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    for (seconds, expected) in [
        (0, StatusCode::OK),
        (1800, StatusCode::OK),
        (5, StatusCode::UNPROCESSABLE_ENTITY),
    ] {
        let (status, body) = h
            .call(
                Method::PATCH,
                "/api/v1/power",
                Some(json!({"standby_after_s": seconds})),
            )
            .await;
        assert_eq!(status, expected);
        if status == StatusCode::OK {
            assert_eq!(body, json!({"mode": "standby", "standby_after_s": seconds}));
        }
    }
    let (status, body) = h
        .call(
            Method::PATCH,
            "/api/v1/night",
            Some(json!({"enabled": true, "start": "23:30", "time_zone": "Europe/Berlin"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "enabled": true, "start": "23:30", "end": "07:00", "fade_min": 5,
            "brightness": 30, "volume": 70, "time_zone": "Europe/Berlin",
        })
    );
    let (status, _) = h
        .call(Method::PATCH, "/api/v1/night", Some(json!({"volume": 5})))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, body) = h
        .call(
            Method::PATCH,
            "/api/v1/device",
            Some(json!({"name": "Bad room"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["name"], "Bad room");
    assert_eq!(
        h.call(Method::POST, "/api/v1/bluetooth/pairing", None)
            .await
            .0,
        StatusCode::ACCEPTED
    );
    let (_, body) = h.call(Method::GET, "/api/v1/bluetooth", None).await;
    assert_eq!(body["pairing"], true);
    assert_eq!(body["devices"][0]["stay_connected"], false);
    for (address, expected) in [
        ("AA:BB:CC:DD:EE:FF", StatusCode::NO_CONTENT),
        ("11:22:33:44:55:66", StatusCode::UNPROCESSABLE_ENTITY),
    ] {
        let (status, _) = h
            .call(
                Method::PATCH,
                &format!("/api/v1/bluetooth/devices/{address}"),
                Some(json!({"stay_connected": true})),
            )
            .await;
        assert_eq!(status, expected);
    }
    let (_, body) = h.call(Method::GET, "/api/v1/bluetooth", None).await;
    assert_eq!(body["devices"][0]["stay_connected"], true);
}

#[tokio::test]
async fn an_app_enrolls_and_gets_a_bearer_token_once() {
    let h = Harness::new("http-enroll-app");
    let (status, _, created) = h
        .send(open(
            Method::POST,
            "/api/v1/enrollments",
            Some(json!({"name": "Phone", "kind": "app"})),
        ))
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(created["code"].as_str().unwrap().len(), 6);
    let id = created["id"].as_str().unwrap();
    let path = format!("/api/v1/enrollments/{id}");
    let (_, _, polled) = h.send(open(Method::GET, &path, None)).await;
    assert_eq!(polled["state"], "pending");

    h.device.answer(Outcome::Confirmed);
    settle().await;
    let (status, headers, polled) = h.send(open(Method::GET, &path, None)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(polled["state"], "confirmed");
    assert_eq!(polled["certificate_fingerprint"], "AB:CD");
    assert!(headers.get(header::SET_COOKIE).is_none());
    let token = polled["token"].as_str().unwrap();
    assert!(h.clients.authenticate(token).is_some());

    let (_, _, again) = h.send(open(Method::GET, &path, None)).await;
    assert_eq!(again, json!({"state": "confirmed"}));
}

#[tokio::test]
async fn a_browser_enrolls_into_a_cookie_that_needs_the_csrf_header_to_change_things() {
    let h = Harness::new("http-enroll-browser");
    let (_, _, created) = h
        .send(open(
            Method::POST,
            "/api/v1/enrollments",
            Some(json!({"name": "Laptop", "kind": "browser"})),
        ))
        .await;
    let path = format!("/api/v1/enrollments/{}", created["id"].as_str().unwrap());
    h.device.answer(Outcome::Confirmed);
    settle().await;
    let (_, headers, polled) = h.send(open(Method::GET, &path, None)).await;
    assert!(polled.get("token").is_none(), "{polled}");
    let cookie = headers[header::SET_COOKIE].to_str().unwrap().to_owned();
    for attribute in ["HttpOnly", "Secure", "SameSite=Strict", "Path=/"] {
        assert!(cookie.contains(attribute), "{cookie}");
    }
    let session = cookie.split(';').next().unwrap().to_owned();
    assert!(session.starts_with(&format!("{COOKIE}=")));

    let with_cookie = |method: Method, csrf: bool| {
        let mut builder = Request::builder()
            .method(method)
            .uri("/api/v1/volume")
            .header(header::COOKIE, session.clone())
            .header(header::CONTENT_TYPE, "application/json");
        if csrf {
            builder = builder.header(CSRF_HEADER, CSRF_VALUE);
        }
        builder.body(Body::from(r#"{"muted":true}"#)).unwrap()
    };
    assert_eq!(
        h.send(with_cookie(Method::GET, false)).await.0,
        StatusCode::OK
    );
    let (status, _, body) = h.send(with_cookie(Method::PATCH, false)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["type"], "csrf_check_failed");
    assert_eq!(
        h.send(with_cookie(Method::PATCH, true)).await.0,
        StatusCode::OK
    );

    // Logging out: deleting the current client clears the cookie.
    let (_, _, clients) = h
        .send(
            Request::builder()
                .uri("/api/v1/clients")
                .header(header::COOKIE, session.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let current = clients
        .as_array()
        .unwrap()
        .iter()
        .find(|client| client["current"] == true)
        .unwrap();
    assert_eq!(current["kind"], "browser");
    let logout = Request::builder()
        .method(Method::DELETE)
        .uri(format!(
            "/api/v1/clients/{}",
            current["id"].as_str().unwrap()
        ))
        .header(header::COOKIE, session.clone())
        .header(CSRF_HEADER, CSRF_VALUE)
        .body(Body::empty())
        .unwrap();
    let (status, headers, _) = h.send(logout).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(
        headers[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .contains("Max-Age=0")
    );
    assert_eq!(
        h.send(with_cookie(Method::GET, false)).await.0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn a_second_enrollment_waits_and_a_rejected_one_issues_nothing() {
    let h = Harness::new("http-enroll-busy");
    let first = open(
        Method::POST,
        "/api/v1/enrollments",
        Some(json!({"name": "Phone", "kind": "app"})),
    );
    let (_, _, created) = h.send(first).await;
    let (status, _, body) = h
        .send(open(
            Method::POST,
            "/api/v1/enrollments",
            Some(json!({"name": "Tablet", "kind": "app"})),
        ))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["type"], "busy");
    h.device.answer(Outcome::Rejected);
    settle().await;
    let path = format!("/api/v1/enrollments/{}", created["id"].as_str().unwrap());
    let (_, _, polled) = h.send(open(Method::GET, &path, None)).await;
    assert_eq!(polled, json!({"state": "rejected"}));
    assert_eq!(h.clients.count(), 1, "only the harness's own client");
}

#[tokio::test]
async fn unknown_api_paths_are_problems_and_without_an_app_the_root_is_too() {
    let h = Harness::new("http-404");
    let (status, _, body) = h.send(open(Method::GET, "/api/v1/nothing", None)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["type"], "not_found");
    let (status, _, _) = h.send(open(Method::GET, "/", None)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = h
        .send(open(Method::POST, "/api/v1/device", Some(json!({}))))
        .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
}

async fn read_frame(body: &mut Body, text: &mut String) {
    let frame = tokio::time::timeout(Duration::from_secs(2), body.frame())
        .await
        .expect("an event arrives")
        .unwrap()
        .unwrap();
    text.push_str(std::str::from_utf8(frame.data_ref().unwrap()).unwrap());
}

#[tokio::test]
async fn the_event_stream_starts_with_every_resource_and_follows_changes() {
    let h = Harness::new("http-events");
    let response = h
        .app
        .clone()
        .oneshot(h.request(Method::GET, "/api/v1/events", None))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let mut body = response.into_body();
    let mut text = String::new();
    for _ in 0..crate::events::RESOURCES.len() {
        read_frame(&mut body, &mut text).await;
    }
    for name in crate::events::RESOURCES {
        assert!(
            text.contains(&format!("event: {name}\n")),
            "{name} in {text}"
        );
    }
    text.clear();
    h.call(Method::PATCH, "/api/v1/sound", Some(json!({"bass": -2})))
        .await;
    read_frame(&mut body, &mut text).await;
    assert!(text.contains("event: sound\ndata: {\"bass\":-2}"), "{text}");
}

#[tokio::test]
async fn the_ninth_stream_ends_the_oldest() {
    let streams = crate::events::Streams::default();
    let device: Arc<dyn crate::ports::Device> = Arc::new(FakeDevice::default());
    let player: Arc<dyn crate::ports::Player> = Arc::new(FakePlayer::default());
    let mut kept = Vec::new();
    for _ in 0..=crate::events::MAX_STREAMS {
        kept.push(crate::events::stream(
            &streams,
            Arc::clone(&device),
            Arc::clone(&player),
        ));
    }
    assert_eq!(streams.open(), crate::events::MAX_STREAMS);
    drop(kept);
    assert_eq!(streams.open(), 0);
}

/// `METHOD /path` for every operation in `docs/openapi.yaml`.
fn documented_routes() -> Vec<String> {
    let spec = include_str!("../../../docs/openapi.yaml");
    let mut routes = Vec::new();
    let mut in_paths = false;
    let mut path = String::new();
    for line in spec.lines() {
        if line == "paths:" {
            in_paths = true;
            continue;
        }
        if in_paths && !line.is_empty() && !line.starts_with(' ') {
            break;
        }
        if let Some(rest) = line.strip_prefix("  /") {
            path = format!("/api/v1/{}", rest.trim_end_matches(':'));
        } else if let Some(method) = line
            .strip_prefix("    ")
            .and_then(|rest| rest.strip_suffix(':'))
            .filter(|method| ["get", "put", "post", "patch", "delete"].contains(method))
        {
            routes.push(format!("{} {path}", method.to_uppercase()));
        }
    }
    routes
}

#[test]
fn the_openapi_file_documents_exactly_the_routes_the_router_serves() {
    let mut documented = documented_routes();
    documented.sort();
    let mut served: Vec<String> = api::ROUTES.iter().map(ToString::to_string).collect();
    served.sort();
    assert_eq!(documented, served);
}

#[tokio::test]
async fn every_listed_route_is_routed() {
    let h = Harness::new("http-routes");
    // The event stream never ends; it has a test of its own.
    for route in api::ROUTES
        .iter()
        .filter(|route| !route.ends_with("/events"))
    {
        let (method, path) = route.split_once(' ').unwrap();
        let path = path
            .replace("{id}", "aux")
            .replace("{slot}", "1")
            .replace("{action}", "next");
        let method = Method::from_bytes(method.as_bytes()).unwrap();
        let request = h.request(method, &path, Some(json!({})));
        let (status, _, _) = h.send(request).await;
        assert_ne!(status, StatusCode::METHOD_NOT_ALLOWED, "{route}");
    }
}

#[tokio::test]
async fn a_picture_needs_a_credential_and_an_address_from_the_device() {
    let h = Harness::new("http-artwork");
    let path = crate::artwork::path("http://127.0.0.1:1/a.png").unwrap();
    assert_eq!(
        h.send(open(Method::GET, &path, None)).await.0,
        StatusCode::UNAUTHORIZED
    );
    let (status, _) = h
        .call(Method::GET, "/api/v1/artwork/aHR0cDovL2EvYi5wbmc", None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, headers, body) = h.send(h.request(Method::GET, &path, None)).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["type"], "upstream_failed");
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
}
