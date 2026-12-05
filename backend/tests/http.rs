use std::io::Write;
use std::process::{Command, Stdio};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
    response::Response,
};
use binbin::{
    auth,
    config::{Config, LogFormat},
    db,
    web::{self, AppState},
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const ORIGIN: &str = "https://binbin.test";

struct Fixture {
    dir: TempDir,
    state: AppState,
    app: Router,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_limits(4096, 12).await
    }

    async fn with_limits(max_file_bytes: u64, max_entries: usize) -> Self {
        Self::in_dir(tempfile::tempdir().unwrap(), max_file_bytes, max_entries).await
    }

    async fn in_dir(dir: TempDir, max_file_bytes: u64, max_entries: usize) -> Self {
        let config = Config {
            data_dir: dir.path().to_owned(),
            static_dir: dir.path().to_owned(),
            bind: "127.0.0.1:0".parse().unwrap(),
            public_url: ORIGIN.parse().unwrap(),
            max_file_bytes,
            max_entries,
            max_paste_bytes: 512,
            log_format: LogFormat::Json,
        };
        let state = AppState::new(config).await.unwrap();
        let app = web::router(state.clone());
        Self { dir, state, app }
    }

    fn cli_raw(&self, arguments: &[&str], input: Option<&str>) -> std::process::Output {
        let mut process = Command::new(env!("CARGO_BIN_EXE_binbin"))
            .env("BINBIN_DATA_DIR", self.dir.path())
            .args(arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if let Some(input) = input {
            process
                .stdin
                .take()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
        }
        process.wait_with_output().unwrap()
    }

    fn cli(&self, arguments: &[&str], input: Option<&str>) -> std::process::Output {
        let output = self.cli_raw(arguments, input);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }

    async fn login(&self, username: &str, password: &str) -> String {
        let response = self
            .json(
                "POST",
                "/api/login",
                None,
                json!({ "username": username, "password": password }),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
        assert!(cookie.contains("HttpOnly; SameSite=Lax; Max-Age=604800; Secure"));
        cookie.split(';').next().unwrap().to_owned()
    }

    async fn user(&self, name: &str) -> String {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let hash = auth::hash_password("test password".to_owned())
            .await
            .unwrap();
        sqlx::query("INSERT INTO users VALUES (?, ?, ?)")
            .bind(id)
            .bind(name)
            .bind(hash)
            .execute(&self.state.db)
            .await
            .unwrap();
        self.login(name, "test password").await
    }

    async fn request(&self, request: Request<Body>) -> Response {
        self.app.clone().oneshot(request).await.unwrap()
    }

    async fn json(&self, method: &str, path: &str, cookie: Option<&str>, body: Value) -> Response {
        let request = request(method, path, cookie);
        self.request(
            request
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
    }

    async fn get(&self, path: &str, cookie: Option<&str>) -> Response {
        self.request(request("GET", path, cookie).body(Body::empty()).unwrap())
            .await
    }
}

fn request(method: &str, path: &str, cookie: Option<&str>) -> axum::http::request::Builder {
    let builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::ORIGIN, ORIGIN);
    if let Some(cookie) = cookie {
        builder.header(header::COOKIE, cookie)
    } else {
        builder
    }
}

async fn json_body(response: Response, status: StatusCode) -> Value {
    let actual = response.status();
    let body = to_bytes(response.into_body(), 2_000_000).await.unwrap();
    assert_eq!(actual, status, "{}", String::from_utf8_lossy(&body));
    serde_json::from_slice(&body).unwrap()
}

fn public_path(share: &Value) -> String {
    format!(
        "/api/public/shares/{}",
        share["url"].as_str().unwrap().rsplit('/').next().unwrap()
    )
}

#[tokio::test]
async fn accounts_owner_isolation_and_public_pastes() {
    let fixture = Fixture::new().await;
    fixture.cli(
        &["user", "add", "Alice", "--password-stdin"],
        Some("secret A\n"),
    );
    let alice = fixture.login("Alice", "secret A").await;
    let bob = fixture.user("bob").await;
    let bad_origin = Request::post("/api/logout")
        .header(header::ORIGIN, "https://elsewhere.test")
        .header(header::COOKIE, &alice)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        fixture.request(bad_origin).await.status(),
        StatusCode::FORBIDDEN
    );
    let response = fixture
        .json(
            "POST",
            "/api/shares/pastes",
            Some(&alice),
            json!({"title":"Über notes", "text":"<script>\r\nHello\rWorld\n", "language":"text"}),
        )
        .await;
    let share = json_body(response, StatusCode::CREATED).await;
    assert_eq!(share["lineCount"], 3);
    let second = fixture
        .json(
            "POST",
            "/api/shares/pastes",
            Some(&alice),
            json!({"title":"Other notes", "text":"Second", "language":"text"}),
        )
        .await;
    let second = json_body(second, StatusCode::CREATED).await;
    let list = json_body(
        fixture
            .get("/api/shares?limit=1&kind=paste", Some(&alice))
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(list["total"], 2);
    let next = list["next"].as_str().unwrap();
    let older = json_body(
        fixture
            .get(
                &format!("/api/shares?limit=1&kind=paste&before={next}"),
                Some(&alice),
            )
            .await,
        StatusCode::OK,
    )
    .await;
    let ids = [&list["items"][0]["id"], &older["items"][0]["id"]];
    assert!(ids.contains(&&share["id"]) && ids.contains(&&second["id"]));
    let found = json_body(
        fixture.get("/api/shares?q=%C3%9CBER", Some(&alice)).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(found["items"][0]["id"], share["id"]);
    let bob_list = json_body(fixture.get("/api/shares", Some(&bob)).await, StatusCode::OK).await;
    assert_eq!(bob_list["total"], 0);
    let owner_route = format!("/api/shares/{}", share["id"].as_str().unwrap());
    assert_eq!(
        fixture
            .json("DELETE", &owner_route, Some(&bob), Value::Null)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    let public = fixture.get(&public_path(&share), None).await;
    assert_eq!(public.headers()[header::CACHE_CONTROL], "no-store");
    let public = json_body(public, StatusCode::OK).await;
    assert_eq!(public["text"], "<script>\r\nHello\rWorld\n");
    assert!(public.get("ownerId").is_none() && public.get("token").is_none());

    fixture.cli(
        &["user", "passwd", "alice", "--password-stdin"],
        Some("new password\n"),
    );
    assert_eq!(
        fixture.get("/api/session", Some(&alice)).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let alice = fixture.login("alice", "new password").await;
    let canceled = fixture.cli(&["user", "delete", "alice"], Some("n\n"));
    assert!(String::from_utf8_lossy(&canceled.stdout).contains("2 active share(s)"));
    assert_eq!(
        fixture.get(&public_path(&share), None).await.status(),
        StatusCode::OK
    );
    fixture.cli(&["user", "delete", "alice", "--yes"], None);
    assert_eq!(
        fixture.get("/api/session", Some(&alice)).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        fixture.get(&public_path(&share), None).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        fixture
            .json("POST", "/api/logout", Some(&bob), Value::Null)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        fixture.get("/api/session", Some(&bob)).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let not_found = fixture.get("/api/no-route", None).await;
    assert_eq!(
        json_body(not_found, StatusCode::NOT_FOUND).await["code"],
        "route_not_found"
    );
}

#[tokio::test]
async fn paste_retries_publish_once_and_a_revoked_key_cannot_republish() {
    let fixture = Fixture::new().await;
    let owner = fixture.user("owner").await;
    let other = fixture.user("other").await;
    let key = retry_key();
    let publish = |cookie: &str, key: &str| {
        request("POST", "/api/shares/pastes", Some(cookie))
            .header(header::CONTENT_TYPE, "application/json")
            .header("idempotency-key", key)
            .body(Body::from(r#"{"text":"retry once","language":"text"}"#))
            .unwrap()
    };

    let (a, b) = tokio::join!(
        fixture.request(publish(&owner, &key)),
        fixture.request(publish(&owner, &key)),
    );
    let (created, replay) = if a.status() == StatusCode::CREATED {
        (a, b)
    } else {
        (b, a)
    };
    let created = json_body(created, StatusCode::CREATED).await;
    let replay = json_body(replay, StatusCode::OK).await;
    assert_eq!(created["url"], replay["url"]);
    let independent = json_body(
        fixture.request(publish(&other, &key)).await,
        StatusCode::CREATED,
    )
    .await;
    assert_ne!(independent["url"], created["url"]);

    let path = format!("/api/shares/{}", created["id"].as_str().unwrap());
    let deleted = fixture
        .request(
            request("DELETE", &path, Some(&owner))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    let revoked = json_body(
        fixture.request(publish(&owner, &key)).await,
        StatusCode::GONE,
    )
    .await;
    assert_eq!(revoked["code"], "paste_retry_revoked");

    let old_time = db::now() - 25 * 60 * 60 * 1000;
    let old_key = format!("{old_time}-{}", uuid::Uuid::new_v4());
    sqlx::query("INSERT INTO paste_requests (owner_id, retry_key, key_time) SELECT id, ?, ? FROM users WHERE username = 'owner'")
        .bind(&old_key)
        .bind(old_time)
        .execute(&fixture.state.db)
        .await
        .unwrap();
    force_cleanup(&fixture).await;
    let expired = json_body(
        fixture.request(publish(&owner, &old_key)).await,
        StatusCode::GONE,
    )
    .await;
    assert_eq!(expired["code"], "paste_retry_expired");
}

#[tokio::test]
async fn paste_limits_and_login_throttling() {
    let fixture = Fixture::new().await;
    let cookie = fixture.user("owner").await;
    let large = fixture
        .json(
            "POST",
            "/api/shares/pastes",
            Some(&cookie),
            json!({"text":"é".repeat(257), "language":"text"}),
        )
        .await;
    assert_eq!(
        json_body(large, StatusCode::PAYLOAD_TOO_LARGE).await["code"],
        "limit_exceeded"
    );
    for _ in 0..8 {
        let attempt = fixture
            .json(
                "POST",
                "/api/login",
                None,
                json!({"username":"missing","password":"wrong"}),
            )
            .await;
        assert_eq!(attempt.status(), StatusCode::UNAUTHORIZED);
    }
    let limited = fixture
        .json(
            "POST",
            "/api/login",
            None,
            json!({"username":"missing","password":"wrong"}),
        )
        .await;
    assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
}

fn retry_key() -> String {
    format!("{}-{}", db::now(), uuid::Uuid::new_v4())
}

fn multipart(manifest: Value, files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut body = format!(
        "--binbin\r\nContent-Disposition: form-data; name=\"manifest\"\r\n\r\n{manifest}\r\n"
    )
    .into_bytes();
    for (name, data) in files {
        body.extend_from_slice(format!("--binbin\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"ignored\"\r\n\r\n").as_bytes());
        body.extend_from_slice(data);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(b"--binbin--\r\n");
    body
}

fn upload_request(cookie: &str, key: &str, body: Body) -> Request<Body> {
    request("POST", "/api/shares/files", Some(cookie))
        .header("idempotency-key", key)
        .header(header::CONTENT_TYPE, "multipart/form-data; boundary=binbin")
        .body(body)
        .unwrap()
}

fn draft(path: &str, size: usize) -> Value {
    json!({ "entries": [{ "path":path, "kind":"file", "part":"file-0", "size":size }] })
}

async fn object_for(fixture: &Fixture, key: &str) -> Option<String> {
    sqlx::query_scalar(
        "SELECT object_key FROM upload_requests WHERE retry_key = ? AND state = 'receiving'",
    )
    .bind(key)
    .fetch_optional(&fixture.state.db)
    .await
    .unwrap()
}

async fn receiving(fixture: &Fixture, key: &str) -> String {
    for _ in 0..200 {
        if let Some(object) = object_for(fixture, key).await {
            return object;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("upload did not enter the receiving state")
}

async fn force_cleanup(fixture: &Fixture) {
    sqlx::query("UPDATE cleanup_jobs SET due_at = 0")
        .execute(&fixture.state.db)
        .await
        .unwrap();
    fixture
        .state
        .storage
        .maintain(&fixture.state.db)
        .await
        .unwrap();
}

#[tokio::test]
async fn nested_unicode_files_classic_zip_lost_response_and_revocation() {
    let fixture = Fixture::new().await;
    let owner = fixture.user("owner").await;
    let other = fixture.user("other").await;
    let key = retry_key();
    let files = multipart(
        json!({
            "title":"Répertoire", "entries":[
                {"path":"kit/子/é.txt", "kind":"file", "part":"file-0", "size":5},
                {"path":"kit/empty", "kind":"directory"},
                {"path":"kit/zero", "kind":"file", "part":"file-1", "size":0}
            ]
        }),
        &[("file-0", b"hello"), ("file-1", b"")],
    );
    let response = fixture
        .request(upload_request(&owner, &key, Body::from(files.clone())))
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    drop(response); // The commit succeeded but the browser never received the response.
    let upload_route = format!("/api/uploads/{key}");
    let status = json_body(
        fixture.get(&upload_route, Some(&owner)).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(status["state"], "committed");
    let share = &status["share"];
    assert_eq!(share["fileCount"], 2);
    assert_eq!(share["totalBytes"], 5);
    assert_eq!(
        json_body(
            fixture.get(&upload_route, Some(&other)).await,
            StatusCode::OK
        )
        .await["state"],
        "missing"
    );
    let repeated = fixture
        .request(upload_request(&owner, &key, Body::from(files.clone())))
        .await;
    assert_eq!(json_body(repeated, StatusCode::OK).await, *share);

    let public = public_path(share);
    let meta = json_body(fixture.get(&public, None).await, StatusCode::OK).await;
    let entries = meta["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 5);
    let entry = entries
        .iter()
        .find(|item| item["path"] == "kit/子/é.txt")
        .unwrap();
    let file_route = format!("{public}/files/{}", entry["id"].as_str().unwrap());
    let file = fixture.get(&file_route, None).await;
    assert_eq!(file.status(), StatusCode::OK);
    assert_eq!(file.headers()[header::CACHE_CONTROL], "no-store");
    assert!(
        file.headers()[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .ends_with("filename*=UTF-8''%C3%A9.txt")
    );

    let archive_route = format!("{public}/archive.zip");
    let zip = fixture.get(&archive_route, None).await;
    assert_eq!(zip.status(), StatusCode::OK);
    let zip_data = to_bytes(zip.into_body(), 64 * 1024).await.unwrap();
    assert!(!zip_data.windows(4).any(|chunk| chunk == b"PK\x06\x06"));
    let archive_path = fixture.dir.path().join("download.zip");
    std::fs::write(&archive_path, zip_data).unwrap();
    // A standard external reader verifies CRCs and the Unicode and empty directory entries.
    let result = Command::new("unzip")
        .arg("-t")
        .arg(&archive_path)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
    let names = Command::new("python3")
        .args(["-c", "import sys, zipfile; z = zipfile.ZipFile(sys.argv[1]); assert z.read('kit/子/é.txt') == b'hello'; assert z.getinfo('kit/empty/').is_dir()"])
        .arg(&archive_path).output().unwrap();
    assert!(
        names.status.success(),
        "{}",
        String::from_utf8_lossy(&names.stderr)
    );

    let unrelated = json_body(
        fixture
            .request(upload_request(
                &other,
                &retry_key(),
                Body::from(multipart(draft("other.txt", 1), &[("file-0", b"x")])),
            ))
            .await,
        StatusCode::CREATED,
    )
    .await;
    let unrelated_route = format!(
        "{}/files/{}",
        public_path(&unrelated),
        entry["id"].as_str().unwrap()
    );
    assert_eq!(
        fixture.get(&unrelated_route, None).await.status(),
        StatusCode::NOT_FOUND
    );

    let id = share["id"].as_str().unwrap();
    let object = fixture.dir.path().join("objects").join(id);
    assert_eq!(
        fixture
            .json(
                "DELETE",
                &format!("/api/shares/{id}"),
                Some(&owner),
                Value::Null
            )
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        fixture.get(&file_route, None).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        fixture.get(&archive_route, None).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        fixture.get(&public, None).await.status(),
        StatusCode::NOT_FOUND
    );
    force_cleanup(&fixture).await;
    assert!(
        object.exists(),
        "an accepted download must retain its files"
    );
    assert_eq!(to_bytes(file.into_body(), 10).await.unwrap(), "hello");
    force_cleanup(&fixture).await;
    assert!(!object.exists());
    assert_eq!(
        json_body(
            fixture.get(&upload_route, Some(&owner)).await,
            StatusCode::OK
        )
        .await["state"],
        "revoked"
    );
    assert_eq!(
        fixture
            .request(upload_request(&owner, &key, Body::from(files)))
            .await
            .status(),
        StatusCode::GONE
    );
}

#[tokio::test]
async fn malformed_manifests_and_actual_limits_are_detected() {
    let fixture = Fixture::new().await;
    let owner = fixture.user("owner").await;
    let cases = [
        (draft("../escape", 1), "/../escape", StatusCode::BAD_REQUEST),
        (draft("X:/escape", 1), "X:/escape", StatusCode::BAD_REQUEST),
        (
            draft("folder/NUL.txt", 1),
            "folder/NUL.txt",
            StatusCode::BAD_REQUEST,
        ),
        (draft("large", 4097), "large", StatusCode::PAYLOAD_TOO_LARGE),
        (
            json!({"entries": [
                {"path":"parent", "kind":"file","part":"file-0","size":1},
                {"path":"parent/child", "kind":"directory"}
            ]}),
            "parent",
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"entries": [
                {"path":"parent", "kind":"directory"},
                {"path":"parent", "kind":"directory"}
            ]}),
            "parent",
            StatusCode::BAD_REQUEST,
        ),
        (
            draft("a/b/c/d/e/f/g/h/i/j/k/l/m", 1),
            "a/b/c/d/e/f/g/h/i/j/k/l",
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
    ];
    for (manifest, expected_path, status) in cases {
        let response = fixture
            .request(upload_request(
                &owner,
                &retry_key(),
                Body::from(multipart(manifest, &[])),
            ))
            .await;
        assert_eq!(
            json_body(response, status).await["path"],
            expected_path.trim_start_matches('/')
        );
    }

    for (size, bytes, status) in [
        (4096, vec![0; 4097], StatusCode::PAYLOAD_TOO_LARGE),
        (2, vec![0; 3], StatusCode::BAD_REQUEST),
        (2, vec![0; 1], StatusCode::BAD_REQUEST),
    ] {
        let response = fixture
            .request(upload_request(
                &owner,
                &retry_key(),
                Body::from(multipart(draft("actual", size), &[("file-0", &bytes)])),
            ))
            .await;
        assert_eq!(json_body(response, status).await["path"], "actual");
    }
    let missing = fixture
        .request(upload_request(
            &owner,
            &retry_key(),
            Body::from(multipart(draft("missing", 1), &[])),
        ))
        .await;
    assert_eq!(
        json_body(missing, StatusCode::BAD_REQUEST).await["path"],
        "missing"
    );
    assert!(
        matches!(fixture.state.storage.reserve(u64::MAX).await, Err(error) if error.kind() == std::io::ErrorKind::StorageFull)
    );
    force_cleanup(&fixture).await;
    assert_eq!(
        std::fs::read_dir(fixture.dir.path().join("staging"))
            .unwrap()
            .count(),
        0
    );
    assert_eq!(
        std::fs::read_dir(fixture.dir.path().join("objects"))
            .unwrap()
            .count(),
        0
    );
}

#[tokio::test]
async fn interruption_in_flight_retry_and_concurrent_cli_deletion() {
    use tokio::sync::oneshot;
    let fixture = Fixture::new().await;
    let owner = fixture.user("owner").await;
    let key = retry_key();
    let (release, interrupted) = oneshot::channel::<()>();
    let bytes = multipart(draft("first", 6), &[("file-0", b"abcdef")]);
    let partial = bytes[..bytes.len() - 12].to_vec();
    let body = Body::from_stream(async_stream::stream! {
        yield Ok::<_, std::io::Error>(bytes::Bytes::from(partial));
        let _ = interrupted.await;
        yield Err(std::io::Error::from(std::io::ErrorKind::ConnectionReset));
    });
    let pending = tokio::spawn(
        fixture
            .app
            .clone()
            .oneshot(upload_request(&owner, &key, body)),
    );
    let object = receiving(&fixture, &key).await;
    let response = fixture
        .request(upload_request(&owner, &key, Body::from(bytes.clone())))
        .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    release.send(()).unwrap();
    let response = pending.await.unwrap().unwrap();
    let body = json_body(response, StatusCode::BAD_REQUEST).await;
    assert_eq!(body["code"], "upload_interrupted");
    assert_eq!(body["retryable"], true);
    force_cleanup(&fixture).await;
    assert!(!fixture.dir.path().join("staging").join(object).exists());

    let share = json_body(
        fixture
            .request(upload_request(&owner, &key, Body::from(bytes.clone())))
            .await,
        StatusCode::CREATED,
    )
    .await;
    let second_key = retry_key();
    let (release, finish) = oneshot::channel::<()>();
    let second = Body::from_stream(async_stream::stream! {
        let suffix = bytes.len() - 12;
        yield Ok::<_, std::io::Error>(bytes::Bytes::copy_from_slice(&bytes[..suffix]));
        finish.await.unwrap();
        yield Ok(bytes::Bytes::copy_from_slice(&bytes[suffix..]));
    });
    let pending = tokio::spawn(fixture.app.clone().oneshot(upload_request(
        &owner,
        &second_key,
        second,
    )));
    let object = receiving(&fixture, &second_key).await;
    fixture.cli(&["user", "delete", "owner", "--yes"], None);
    assert_eq!(
        fixture.get("/api/session", Some(&owner)).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        fixture.get(&public_path(&share), None).await.status(),
        StatusCode::NOT_FOUND
    );
    force_cleanup(&fixture).await;
    release.send(()).unwrap();
    assert_eq!(
        pending.await.unwrap().unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    force_cleanup(&fixture).await;
    assert!(!fixture.dir.path().join("objects").join(object).exists());
    assert_eq!(
        std::fs::read_dir(fixture.dir.path().join("objects"))
            .unwrap()
            .count(),
        0
    );
}

#[tokio::test]
async fn staging_publish_cleanup_failures_and_restart_recovery() {
    let fixture = Fixture::new().await;
    let owner = fixture.user("owner").await;
    let root = fixture.dir.path();
    let staging = root.join("staging");
    let objects = root.join("objects");
    let bytes = multipart(draft("test.txt", 4), &[("file-0", b"test")]);
    let key = retry_key();
    let spare = root.join("spare");

    std::fs::rename(&staging, &spare).unwrap();
    std::fs::write(&staging, b"block staging").unwrap();
    let response = fixture
        .request(upload_request(&owner, &key, Body::from(bytes.clone())))
        .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    std::fs::remove_file(&staging).unwrap();
    std::fs::rename(&spare, &staging).unwrap();
    force_cleanup(&fixture).await;

    std::fs::rename(&objects, &spare).unwrap();
    std::fs::write(&objects, b"block publish and cleanup").unwrap();
    let response = fixture
        .request(upload_request(&owner, &key, Body::from(bytes.clone())))
        .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    force_cleanup(&fixture).await;
    let attempts: i64 = sqlx::query_scalar("SELECT attempts FROM cleanup_jobs")
        .fetch_one(&fixture.state.db)
        .await
        .unwrap();
    assert_eq!(attempts, 1);
    std::fs::remove_file(&objects).unwrap();
    std::fs::rename(&spare, &objects).unwrap();
    force_cleanup(&fixture).await;

    let share = json_body(
        fixture
            .request(upload_request(&owner, &key, Body::from(bytes.clone())))
            .await,
        StatusCode::CREATED,
    )
    .await;
    let stale_key = retry_key();
    let staged = uuid::Uuid::new_v4().simple().to_string();
    let orphan = uuid::Uuid::new_v4().simple().to_string();
    let owner_id: String = sqlx::query_scalar("SELECT id FROM users WHERE username = 'owner'")
        .fetch_one(&fixture.state.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO upload_requests(owner_id, retry_key, key_time, started_at, state, object_key) VALUES (?, ?, ?, ?, 'receiving', ?)")
        .bind(owner_id).bind(&stale_key).bind(db::now()).bind(db::now()).bind(&staged).execute(&fixture.state.db).await.unwrap();
    std::fs::create_dir(staging.join(&staged)).unwrap();
    std::fs::create_dir(objects.join(&orphan)).unwrap();
    let live_id = share["id"].as_str().unwrap();
    std::fs::create_dir(staging.join(live_id)).unwrap();
    let config = (*fixture.state.config).clone();
    assert!(
        binbin::storage::Storage::open(root).await.is_err(),
        "only one server can own the volume"
    );
    drop(fixture.app);
    drop(fixture.state);
    let state = AppState::new(config).await.unwrap();
    let app = web::router(state.clone());
    let fixture = Fixture {
        dir: fixture.dir,
        state,
        app,
    };
    force_cleanup(&fixture).await;
    assert!(!staging.join(staged).exists());
    assert!(!objects.join(orphan).exists());
    assert!(!staging.join(live_id).exists());
    assert!(objects.join(live_id).exists());
    assert_eq!(
        fixture.get(&public_path(&share), None).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        json_body(
            fixture
                .get(&format!("/api/uploads/{stale_key}"), Some(&owner))
                .await,
            StatusCode::OK
        )
        .await["state"],
        "failed"
    );
    let expired = format!("{}-{}", db::now() - 90_000_000, uuid::Uuid::new_v4());
    assert_eq!(
        fixture
            .request(upload_request(&owner, &expired, Body::from(bytes)))
            .await
            .status(),
        StatusCode::GONE
    );
}

#[tokio::test]
async fn multipart_framing_has_a_separate_budget_and_accepts_fragmented_input() {
    use bytes::Bytes;
    use futures_lite::{StreamExt, stream};
    use std::{io, time::Duration};

    let fixture = Fixture::new().await;
    let owner = fixture.user("owner").await;
    let mut invalid =
        b"--binbin\r\nContent-Disposition: form-data; name=\"manifest\"\r\nX-Header: ".to_vec();
    invalid.resize(9 * 1024, b'a');
    let body = Body::from_stream(
        stream::once(Ok::<_, io::Error>(Bytes::from(invalid))).chain(stream::pending()),
    );
    let response = tokio::time::timeout(
        Duration::from_secs(2),
        fixture.request(upload_request(&owner, &retry_key(), body)),
    )
    .await
    .expect("an oversized header must be rejected before the next body chunk");
    let error = json_body(response, StatusCode::PAYLOAD_TOO_LARGE).await;
    assert_eq!(error["code"], "limit_exceeded");
    assert!(error["message"].as_str().unwrap().contains("part headers"));
    assert_eq!(
        std::fs::read_dir(fixture.dir.path().join("staging"))
            .unwrap()
            .count(),
        0
    );

    let body = Body::from(vec![b' '; 256 * 1024]);
    let response = fixture
        .request(upload_request(&owner, &retry_key(), body))
        .await;
    assert_eq!(
        json_body(response, StatusCode::PAYLOAD_TOO_LARGE).await["code"],
        "limit_exceeded"
    );

    let payload = b"one\r\n--binbi\r\ntwo";
    let bytes = multipart(
        draft("fragmented.txt", payload.len()),
        &[("file-0", payload)],
    );
    let body = Body::from_stream(stream::iter(
        bytes
            .into_iter()
            .map(|byte| Ok::<_, io::Error>(Bytes::copy_from_slice(&[byte]))),
    ));
    let share = json_body(
        fixture
            .request(upload_request(&owner, &retry_key(), body))
            .await,
        StatusCode::CREATED,
    )
    .await;
    let public = public_path(&share);
    let meta = json_body(fixture.get(&public, None).await, StatusCode::OK).await;
    let file = fixture
        .get(
            &format!(
                "{public}/files/{}",
                meta["entries"][0]["id"].as_str().unwrap()
            ),
            None,
        )
        .await;
    assert_eq!(to_bytes(file.into_body(), 128).await.unwrap(), &payload[..]);
}

#[tokio::test]
async fn simultaneous_uploads_are_bounded_and_stalled_bodies_time_out() {
    use bytes::Bytes;
    use std::{future, io, time::Duration};
    use tokio::{sync::oneshot, time};

    let fixture = Fixture::new().await;
    let owner = fixture.user("owner").await;
    let mut running = Vec::new();
    for _ in 0..4 {
        let key = retry_key();
        let (entered, polled) = oneshot::channel();
        let body = Body::from_stream(async_stream::stream! {
            entered.send(()).unwrap();
            future::pending::<()>().await;
            yield Ok::<Bytes, io::Error>(Bytes::new());
        });
        let task = tokio::spawn(
            fixture
                .app
                .clone()
                .oneshot(upload_request(&owner, &key, body)),
        );
        polled.await.unwrap();
        running.push((key, task));
    }
    let bytes = multipart(draft("another", 1), &[("file-0", b"x")]);
    let response = fixture
        .request(upload_request(
            &owner,
            &retry_key(),
            Body::from(bytes.clone()),
        ))
        .await;
    assert_eq!(
        json_body(response, StatusCode::TOO_MANY_REQUESTS).await["code"],
        "uploads_busy"
    );

    time::pause();
    time::advance(Duration::from_secs(61)).await;
    time::resume();
    for (key, task) in running {
        let response = time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(
            json_body(response, StatusCode::REQUEST_TIMEOUT).await["code"],
            "upload_timeout"
        );
        let status = fixture
            .get(&format!("/api/uploads/{key}"), Some(&owner))
            .await;
        assert_eq!(json_body(status, StatusCode::OK).await["state"], "failed");
    }
    let retry = fixture
        .request(upload_request(&owner, &retry_key(), Body::from(bytes)))
        .await;
    assert_eq!(retry.status(), StatusCode::CREATED);
}

#[tokio::test]
async fn disconnect_during_the_upload_claim_does_not_strand_the_retry_key() {
    let fixture = Fixture::new().await;
    let owner = fixture.user("owner").await;
    let mut state = fixture.state.clone();
    state.db = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(state.db.connect_options().as_ref().clone())
        .await
        .unwrap();
    let (commit_started, started) = tokio::sync::oneshot::channel();
    let (resume, wait_for_resume) = std::sync::mpsc::channel();
    let mut commit_started = Some(commit_started);
    {
        let mut connection = state.db.acquire().await.unwrap();
        connection
            .lock_handle()
            .await
            .unwrap()
            .set_commit_hook(move || {
                if let Some(started) = commit_started.take()
                    && started.send(()).is_ok()
                {
                    let _ = wait_for_resume.recv_timeout(std::time::Duration::from_secs(5));
                }
                true
            });
    }

    let key = retry_key();
    let body = Body::from(multipart(draft("claim.txt", 1), &[("file-0", b"x")]));
    let upload = tokio::spawn(web::router(state).oneshot(upload_request(&owner, &key, body)));
    let wait = std::time::Duration::from_secs(5);
    tokio::time::timeout(wait, started).await.unwrap().unwrap();
    upload.abort();
    assert!(upload.await.unwrap_err().is_cancelled());
    resume.send(()).unwrap();

    let url = format!("/api/uploads/{key}");
    tokio::time::timeout(wait, async {
        loop {
            let status = json_body(fixture.get(&url, Some(&owner)).await, StatusCode::OK).await;
            if status["state"] == "committed" {
                assert_eq!(status["share"]["title"], "claim.txt");
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("upload did not finish after its request disconnected during the claim");
}

#[tokio::test]
async fn disconnect_during_publication_still_returns_the_original_share_on_retry() {
    use std::time::Duration;
    use tokio::{sync::oneshot, time};

    let fixture = Fixture::new().await;
    let owner = fixture.user("owner").await;
    let key = retry_key();
    let bytes = multipart(draft("still-saved.txt", 5), &[("file-0", b"saved")]);
    let transfer = bytes.clone();
    let (release, finish) = oneshot::channel();
    let body = Body::from_stream(async_stream::stream! {
        let closing = transfer.len() - b"--binbin--\r\n".len();
        yield Ok::<_, std::io::Error>(bytes::Bytes::copy_from_slice(&transfer[..closing]));
        finish.await.unwrap();
        yield Ok(bytes::Bytes::copy_from_slice(&transfer[closing..]));
    });
    let request = tokio::spawn(
        fixture
            .app
            .clone()
            .oneshot(upload_request(&owner, &key, body)),
    );
    let id = receiving(&fixture, &key).await;
    let writer = fixture
        .state
        .db
        .begin_with("BEGIN IMMEDIATE")
        .await
        .unwrap();
    release.send(()).unwrap();
    let published = fixture.dir.path().join("objects").join(&id);
    time::timeout(Duration::from_secs(2), async {
        while !published.exists() {
            time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("files should be published while the database writer is held");
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    writer.commit().await.unwrap();

    let status_path = format!("/api/uploads/{key}");
    let share = time::timeout(Duration::from_secs(2), async {
        loop {
            let status = json_body(
                fixture.get(&status_path, Some(&owner)).await,
                StatusCode::OK,
            )
            .await;
            if status["state"] == "committed" {
                break status["share"].clone();
            }
            assert_eq!(status["state"], "receiving");
            time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the attempt should commit after the caller disconnects");
    assert_eq!(share["id"], id);
    let replay = fixture
        .request(upload_request(&owner, &key, Body::from(bytes)))
        .await;
    assert_eq!(json_body(replay, StatusCode::OK).await, share);
    assert_eq!(
        json_body(
            fixture.get("/api/shares", Some(&owner)).await,
            StatusCode::OK
        )
        .await["total"],
        1
    );
}

#[tokio::test]
async fn an_accepted_archive_holds_its_read_guard_until_streamed() {
    let fixture = Fixture::with_limits(256 * 1024, 12).await;
    let owner = fixture.user("owner").await;
    // The payload exceeds the archive pipe's capacity, so completion waits for the reader.
    let payload = vec![b'a'; 192 * 1024];
    let bytes = multipart(draft("large.bin", payload.len()), &[("file-0", &payload)]);
    let share = json_body(
        fixture
            .request(upload_request(&owner, &retry_key(), Body::from(bytes)))
            .await,
        StatusCode::CREATED,
    )
    .await;
    let id = share["id"].as_str().unwrap();
    let object = fixture.dir.path().join("objects").join(id);
    let path = format!("{}/archive.zip", public_path(&share));
    let archive = fixture.get(&path, None).await;
    assert_eq!(archive.status(), StatusCode::OK);
    let deleted = fixture
        .json(
            "DELETE",
            &format!("/api/shares/{id}"),
            Some(&owner),
            Value::Null,
        )
        .await;
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        fixture.get(&path, None).await.status(),
        StatusCode::NOT_FOUND
    );
    force_cleanup(&fixture).await;
    assert!(object.exists());
    let archive = to_bytes(archive.into_body(), 256 * 1024).await.unwrap();
    assert!(
        archive
            .windows(payload.len())
            .any(|window| window == payload)
    );
    force_cleanup(&fixture).await;
    assert!(!object.exists());
}

#[tokio::test]
async fn publishing_a_large_folder_manifest_retains_every_entry() {
    let fixture = Fixture::with_limits(4096, 750).await;
    let owner = fixture.user("owner").await;
    let entries: Vec<_> = (0..520)
        .map(|i| json!({"path": format!("folder-{i}"), "kind": "directory"}))
        .collect();
    let bytes = multipart(json!({"entries": entries}), &[]);
    let share = json_body(
        fixture
            .request(upload_request(&owner, &retry_key(), Body::from(bytes)))
            .await,
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(share["fileCount"], 0);
    assert_eq!(share["hasFolders"], true);
    let meta = json_body(
        fixture.get(&public_path(&share), None).await,
        StatusCode::OK,
    )
    .await;
    let saved = meta["entries"].as_array().unwrap();
    assert_eq!(saved.len(), entries.len());
    assert!(entries.iter().all(|expected| {
        saved
            .iter()
            .any(|entry| entry["path"] == expected["path"] && entry["kind"] == "directory")
    }));
}

#[tokio::test]
async fn concurrent_startups_share_one_sqlite_migration_inventory() {
    let dir = tempfile::tempdir().unwrap();
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..6 {
        let path = dir.path().to_owned();
        tasks.spawn(async move {
            let pool = db::open(&path).await.unwrap();
            let versions: Vec<i64> =
                sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
                    .fetch_all(&pool)
                    .await
                    .unwrap();
            assert!(versions.contains(&1));
            assert!(versions.contains(&2));
            assert!(versions.contains(&3));
            pool.close().await;
        });
    }
    while let Some(task) = tasks.join_next().await {
        task.unwrap();
    }
}

#[tokio::test]
async fn multipart_accepts_eof_after_the_complete_closing_delimiter() {
    let fixture = Fixture::new().await;
    let owner = fixture.user("owner").await;
    let bytes = multipart(draft("short.txt", 5), &[("file-0", b"bytes")]);
    let no_line_ending = &bytes[..bytes.len() - 2];
    let response = fixture
        .request(upload_request(
            &owner,
            &retry_key(),
            Body::from(no_line_ending.to_owned()),
        ))
        .await;
    assert_eq!(
        json_body(response, StatusCode::CREATED).await["totalBytes"],
        5
    );
    let incomplete = &no_line_ending[..no_line_ending.len() - 1];
    let response = fixture
        .request(upload_request(
            &owner,
            &retry_key(),
            Body::from(incomplete.to_owned()),
        ))
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn portable_archive_paths_reject_case_and_normalization_collisions() {
    let fixture = Fixture::new().await;
    let owner = fixture.user("owner").await;
    let cases = [
        (["Kit/one", "kit/two"], "kit"),
        (["Kit/Notes", "Kit/notes"], "Kit/notes"),
        (["ß.txt", "ẞ.txt"], "ẞ.txt"),
        (["é.txt", "e\u{301}.txt"], "e\u{301}.txt"),
    ];
    for ([first, second], affected) in cases {
        let manifest = json!({"entries": [
            {"path": first, "kind": "file", "part": "file-0", "size": 1},
            {"path": second, "kind": "file", "part": "file-1", "size": 1},
        ]});
        let response = fixture
            .request(upload_request(
                &owner,
                &retry_key(),
                Body::from(multipart(manifest, &[])),
            ))
            .await;
        let error = json_body(response, StatusCode::BAD_REQUEST).await;
        assert_eq!(error["path"], affected);
        assert!(error["message"].as_str().unwrap().contains("conflicts"));
    }
}

#[tokio::test]
async fn discarded_keys_cannot_publish_and_completed_shares_survive_discard() {
    use tokio::sync::oneshot;

    let fixture = Fixture::new().await;
    let owner = fixture.user("owner").await;
    let bytes = multipart(draft("file.txt", 5), &[("file-0", b"bytes")]);
    let unused_key = retry_key();
    let discarded = fixture
        .json(
            "POST",
            &format!("/api/uploads/{unused_key}/discard"),
            Some(&owner),
            Value::Null,
        )
        .await;
    assert_eq!(
        json_body(discarded, StatusCode::OK).await["state"],
        "revoked"
    );
    let late = fixture
        .request(upload_request(
            &owner,
            &unused_key,
            Body::from(bytes.clone()),
        ))
        .await;
    assert_eq!(late.status(), StatusCode::GONE);

    let active_key = retry_key();
    let (release, finish) = oneshot::channel();
    let transfer = bytes.clone();
    let body = Body::from_stream(async_stream::stream! {
        let closing = transfer.len() - b"--binbin--\r\n".len();
        yield Ok::<_, std::io::Error>(bytes::Bytes::copy_from_slice(&transfer[..closing]));
        finish.await.unwrap();
        yield Ok(bytes::Bytes::copy_from_slice(&transfer[closing..]));
    });
    let pending = tokio::spawn(fixture.app.clone().oneshot(upload_request(
        &owner,
        &active_key,
        body,
    )));
    let id = receiving(&fixture, &active_key).await;
    let discarded = fixture
        .json(
            "POST",
            &format!("/api/uploads/{active_key}/discard"),
            Some(&owner),
            Value::Null,
        )
        .await;
    assert_eq!(
        json_body(discarded, StatusCode::OK).await["state"],
        "revoked"
    );
    release.send(()).unwrap();
    assert_eq!(pending.await.unwrap().unwrap().status(), StatusCode::GONE);
    force_cleanup(&fixture).await;
    assert!(!fixture.dir.path().join("objects").join(id).exists());

    let saved_key = retry_key();
    let saved = json_body(
        fixture
            .request(upload_request(&owner, &saved_key, Body::from(bytes)))
            .await,
        StatusCode::CREATED,
    )
    .await;
    let status = fixture
        .json(
            "POST",
            &format!("/api/uploads/{saved_key}/discard"),
            Some(&owner),
            Value::Null,
        )
        .await;
    let status = json_body(status, StatusCode::OK).await;
    assert_eq!(status["state"], "committed");
    assert_eq!(status["share"], saved);
    assert_eq!(
        fixture.get(&public_path(&saved), None).await.status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn cli_user_commands_validate_duplicates_missing_users_and_listing() {
    let fixture = Fixture::new().await;
    fixture.cli(
        &["user", "add", "Alice", "--password-stdin"],
        Some("secret\n"),
    );
    let duplicate = fixture.cli_raw(
        &["user", "add", "alice", "--password-stdin"],
        Some("secret\n"),
    );
    assert!(!duplicate.status.success());
    assert!(
        String::from_utf8_lossy(&duplicate.stderr).contains("already exists"),
        "{}",
        String::from_utf8_lossy(&duplicate.stderr)
    );

    let bad_name = fixture.cli_raw(
        &["user", "add", "bad name!", "--password-stdin"],
        Some("secret\n"),
    );
    assert!(!bad_name.status.success());

    let empty_pw = fixture.cli_raw(&["user", "add", "bob", "--password-stdin"], Some("\n"));
    assert!(!empty_pw.status.success());

    let oversized_utf8 = "é".repeat(514) + "\n";
    let too_long = fixture.cli_raw(
        &["user", "add", "bob", "--password-stdin"],
        Some(&oversized_utf8),
    );
    assert!(!too_long.status.success());
    assert!(
        String::from_utf8_lossy(&too_long.stderr).contains("1 to 1024 bytes"),
        "{}",
        String::from_utf8_lossy(&too_long.stderr)
    );

    fixture.cli(
        &["user", "add", "crlf-user", "--password-stdin"],
        Some("crlf-secret\r\n"),
    );
    let _ = fixture.login("crlf-user", "crlf-secret").await;

    let missing_passwd = fixture.cli_raw(
        &["user", "passwd", "ghost", "--password-stdin"],
        Some("secret\n"),
    );
    assert!(!missing_passwd.status.success());
    assert!(String::from_utf8_lossy(&missing_passwd.stderr).contains("does not exist"));

    let missing_delete = fixture.cli_raw(&["user", "delete", "ghost", "--yes"], None);
    assert!(!missing_delete.status.success());

    let cookie = fixture.login("alice", "secret").await;
    json_body(
        fixture
            .json(
                "POST",
                "/api/shares/pastes",
                Some(&cookie),
                json!({"text": "hello", "language": "text"}),
            )
            .await,
        StatusCode::CREATED,
    )
    .await;

    let listed = fixture.cli(&["user", "list"], None);
    let stdout = String::from_utf8_lossy(&listed.stdout);
    assert!(stdout.contains("USERNAME\tID\tSHARES"));
    assert!(stdout.contains("alice\t") && stdout.contains("\t1\n"));
}

#[tokio::test]
async fn api_routing_headers_owner_checks_and_query_validation() {
    let fixture = Fixture::new().await;
    std::fs::write(fixture.dir.path().join("index.html"), "<!doctype html>").unwrap();
    std::fs::create_dir_all(fixture.dir.path().join("assets")).unwrap();
    std::fs::write(
        fixture.dir.path().join("assets").join("app-abc123.js"),
        "console.log(1)",
    )
    .unwrap();

    // Health, readiness, static shell, trailing slash public route, and asset caching
    assert_eq!(
        fixture.get("/healthz", None).await.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        fixture.get("/readyz", None).await.status(),
        StatusCode::NO_CONTENT
    );
    let root = fixture.get("/", None).await;
    assert_eq!(root.status(), StatusCode::OK);
    assert_eq!(root.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(root.headers()[header::REFERRER_POLICY], "same-origin");
    assert_eq!(root.headers()[header::X_FRAME_OPTIONS], "DENY");
    assert_eq!(root.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert!(root.headers().contains_key(header::CONTENT_SECURITY_POLICY));

    let public_shell = fixture.get("/s/some-token/", None).await;
    assert_eq!(public_shell.status(), StatusCode::OK);
    assert_eq!(
        public_shell.headers()[header::REFERRER_POLICY],
        "no-referrer"
    );
    assert_eq!(public_shell.headers()[header::CACHE_CONTROL], "no-store");

    let asset = fixture.get("/assets/app-abc123.js", None).await;
    assert_eq!(asset.status(), StatusCode::OK);
    assert_eq!(
        asset.headers()[header::CACHE_CONTROL],
        "public, max-age=31536000, immutable"
    );
    let missing_asset = fixture.get("/assets/missing.js", None).await;
    assert_eq!(missing_asset.status(), StatusCode::NOT_FOUND);
    assert!(missing_asset.headers().get(header::CACHE_CONTROL).is_none());

    // Method not allowed and missing origin
    let wrong_method = fixture
        .json("POST", "/api/session", None, Value::Null)
        .await;
    assert_eq!(
        json_body(wrong_method, StatusCode::METHOD_NOT_ALLOWED).await["code"],
        "method_not_allowed"
    );
    let no_origin = Request::post("/api/logout").body(Body::empty()).unwrap();
    assert_eq!(
        json_body(fixture.request(no_origin).await, StatusCode::FORBIDDEN).await["code"],
        "origin_mismatch"
    );

    // Owner header mismatch returns 409 session_changed
    let alice = fixture.user("alice").await;
    let mismatch_list = Request::get("/api/shares")
        .header(header::COOKIE, &alice)
        .header("x-binbin-owner", "00000000000000000000000000000000")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        json_body(fixture.request(mismatch_list).await, StatusCode::CONFLICT).await["code"],
        "session_changed"
    );
    let mismatch_logout = Request::post("/api/logout")
        .header(header::ORIGIN, ORIGIN)
        .header(header::COOKIE, &alice)
        .header("x-binbin-owner", "00000000000000000000000000000000")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        json_body(fixture.request(mismatch_logout).await, StatusCode::CONFLICT).await["code"],
        "session_changed"
    );
    // Session must remain intact after mismatched logout
    assert_eq!(
        fixture.get("/api/session", Some(&alice)).await.status(),
        StatusCode::OK
    );

    // Query parameter validation and empty fast path
    let empty = json_body(
        fixture.get("/api/shares?kind=files", Some(&alice)).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(empty["total"], 0);
    assert_eq!(empty["items"].as_array().unwrap().len(), 0);
    assert!(empty["next"].is_null());

    for bad_query in [
        "/api/shares?limit=0",
        "/api/shares?limit=101",
        "/api/shares?kind=unknown",
        &format!("/api/shares?q={}", "a".repeat(121)),
        "/api/shares?before=",
        "/api/shares?before=not-a-cursor",
        "/api/shares?before=123:not-a-uuid",
    ] {
        assert_eq!(
            fixture.get(bad_query, Some(&alice)).await.status(),
            StatusCode::BAD_REQUEST,
            "expected 400 for {bad_query}"
        );
    }

    // Paste validation and derived fallback title trimming
    for bad_paste in [
        json!({"text": "   \r\n\t ", "language": "text"}),
        json!({"text": "ok", "language": "cobol"}),
        json!({"title": "bad\x07title", "text": "ok", "language": "text"}),
        json!({"title": "a".repeat(121), "text": "ok", "language": "text"}),
    ] {
        assert_eq!(
            fixture
                .json("POST", "/api/shares/pastes", Some(&alice), bad_paste)
                .await
                .status(),
            StatusCode::BAD_REQUEST
        );
    }

    let trimmed = json_body(
        fixture
            .json(
                "POST",
                "/api/shares/pastes",
                Some(&alice),
                json!({"text": "  hello world   \nsecond line", "language": "markdown"}),
            )
            .await,
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(trimmed["title"], "hello world");
    assert_eq!(trimmed["lineCount"], 2);
}

#[tokio::test]
async fn archive_edge_cases_and_concurrency_limits() {
    let fixture = Fixture::new().await;
    let owner = fixture.user("owner").await;

    // Paste share rejects file and archive download endpoints
    let paste = json_body(
        fixture
            .json(
                "POST",
                "/api/shares/pastes",
                Some(&owner),
                json!({"title": "Note", "text": "body", "language": "text"}),
            )
            .await,
        StatusCode::CREATED,
    )
    .await;
    let paste_public = public_path(&paste);
    assert_eq!(
        fixture
            .get(&format!("{paste_public}/archive.zip"), None)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        fixture
            .get(&format!("{paste_public}/files/any"), None)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );

    // Archive filename sanitization (".zip" -> "share.zip", uppercase ".ZIP" stripped once)
    for (title, expected_filename) in [
        (".zip", "share.zip"),
        ("Bundle.ZIP", "Bundle.zip"),
        ("a/b\\c", "a-b-c.zip"),
    ] {
        let manifest = json!({
            "title": title,
            "entries": [{ "path": "f.txt", "kind": "file", "part": "file-0", "size": 2 }]
        });
        let share = json_body(
            fixture
                .request(upload_request(
                    &owner,
                    &retry_key(),
                    Body::from(multipart(manifest, &[("file-0", b"ok")])),
                ))
                .await,
            StatusCode::CREATED,
        )
        .await;
        let zip = fixture
            .get(&format!("{}/archive.zip", public_path(&share)), None)
            .await;
        assert_eq!(zip.status(), StatusCode::OK);
        let disposition = zip.headers()[header::CONTENT_DISPOSITION].to_str().unwrap();
        assert!(
            disposition.contains(&format!("filename=\"{expected_filename}\"")),
            "unexpected disposition: {disposition}"
        );
        let _ = to_bytes(zip.into_body(), 64 * 1024).await.unwrap();
    }

    // Archive semaphore saturation returns 429 archives_busy
    let share = json_body(
        fixture
            .request(upload_request(
                &owner,
                &retry_key(),
                Body::from(multipart(draft("a.txt", 1), &[("file-0", b"x")])),
            ))
            .await,
        StatusCode::CREATED,
    )
    .await;
    let permits = fixture
        .state
        .storage
        .archives
        .clone()
        .acquire_many_owned(8)
        .await
        .unwrap();
    let busy = fixture
        .get(&format!("{}/archive.zip", public_path(&share)), None)
        .await;
    let body = json_body(busy, StatusCode::TOO_MANY_REQUESTS).await;
    assert_eq!(body["code"], "archives_busy");
    assert_eq!(body["retryable"], true);

    // HEAD on archive and file returns headers without streaming or acquiring an archive slot
    let archive_head = fixture
        .request(
            request(
                "HEAD",
                &format!("{}/archive.zip", public_path(&share)),
                None,
            )
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    assert_eq!(archive_head.status(), StatusCode::OK);
    assert_eq!(
        archive_head.headers()[header::CONTENT_TYPE],
        "application/zip"
    );
    assert!(
        archive_head.headers()[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .contains("filename=\"a.txt.zip\"")
    );
    assert!(
        to_bytes(archive_head.into_body(), 16)
            .await
            .unwrap()
            .is_empty()
    );
    drop(permits);

    let meta = json_body(
        fixture.get(&public_path(&share), None).await,
        StatusCode::OK,
    )
    .await;
    let entry_id = meta["entries"][0]["id"].as_str().unwrap();
    let file_path = format!("{}/files/{entry_id}", public_path(&share));
    let file_head = fixture
        .request(
            request("HEAD", &file_path, None)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(file_head.status(), StatusCode::OK);
    assert_eq!(
        file_head.headers()[header::CONTENT_TYPE],
        "text/plain; charset=utf-8"
    );
    assert_eq!(file_head.headers()[header::CONTENT_LENGTH], "1");
    assert!(
        to_bytes(file_head.into_body(), 16)
            .await
            .unwrap()
            .is_empty()
    );

    // Download query variations
    for (suffix, expect_attachment) in [
        ("?download", true),
        ("?download=true", true),
        ("?download=TRUE", true),
        ("?download=0", false),
        ("?download=false", false),
    ] {
        let resp = fixture.get(&format!("{file_path}{suffix}"), None).await;
        assert_eq!(resp.status(), StatusCode::OK, "{suffix}");
        let disp = resp.headers()[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap();
        if expect_attachment {
            assert!(disp.starts_with("attachment;"), "{suffix}: {disp}");
        } else {
            assert!(disp.starts_with("inline;"), "{suffix}: {disp}");
        }
        let _ = to_bytes(resp.into_body(), 16).await.unwrap();
    }
}

#[tokio::test]
async fn upload_validation_and_discard_edge_cases() {
    let fixture = Fixture::new().await;
    let owner = fixture.user("owner").await;

    // Missing Idempotency-Key and non-multipart Content-Type
    let missing_key = request("POST", "/api/shares/files", Some(&owner))
        .header(header::CONTENT_TYPE, "multipart/form-data; boundary=binbin")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        fixture.request(missing_key).await.status(),
        StatusCode::BAD_REQUEST
    );
    let wrong_ct = request("POST", "/api/shares/files", Some(&owner))
        .header("idempotency-key", retry_key())
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{}"))
        .unwrap();
    assert_eq!(
        fixture.request(wrong_ct).await.status(),
        StatusCode::BAD_REQUEST
    );

    // Invalid manifest structures and part identifiers
    for bad_manifest in [
        json!({"entries": []}),
        json!({"entries": [{"path": "a", "kind": "file", "part": "manifest", "size": 1}]}),
        json!({"entries": [{"path": "a", "kind": "file", "part": "bad part!", "size": 1}]}),
        json!({"entries": [
            {"path": "a", "kind": "file", "part": "file-0", "size": 1},
            {"path": "b", "kind": "file", "part": "file-0", "size": 1}
        ]}),
    ] {
        let response = fixture
            .request(upload_request(
                &owner,
                &retry_key(),
                Body::from(multipart(bad_manifest, &[])),
            ))
            .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    // Unexpected extra part and deterministic first missing file
    let extra = fixture
        .request(upload_request(
            &owner,
            &retry_key(),
            Body::from(multipart(
                draft("a.txt", 1),
                &[("file-0", b"x"), ("file-1", b"y")],
            )),
        ))
        .await;
    assert_eq!(extra.status(), StatusCode::BAD_REQUEST);

    let two_missing = fixture
        .request(upload_request(
            &owner,
            &retry_key(),
            Body::from(multipart(
                json!({"entries": [
                    {"path": "z.txt", "kind": "file", "part": "file-0", "size": 1},
                    {"path": "a.txt", "kind": "file", "part": "file-1", "size": 1}
                ]}),
                &[],
            )),
        ))
        .await;
    assert_eq!(
        json_body(two_missing, StatusCode::BAD_REQUEST).await["path"],
        "a.txt"
    );

    // Discard invalid key -> 400; expired unused key -> expired without tombstone
    assert_eq!(
        fixture
            .json(
                "POST",
                "/api/uploads/not-a-valid-key/discard",
                Some(&owner),
                Value::Null,
            )
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    let expired_key = format!("{}-{}", db::now() - 90_000_000, uuid::Uuid::new_v4());
    let expired = json_body(
        fixture
            .json(
                "POST",
                &format!("/api/uploads/{expired_key}/discard"),
                Some(&owner),
                Value::Null,
            )
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(expired["state"], "expired");
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM upload_requests WHERE retry_key = ?")
        .bind(&expired_key)
        .fetch_one(&fixture.state.db)
        .await
        .unwrap();
    assert_eq!(rows, 0);

    // Zero-byte reservation and graceful worker shutdown
    let mut zero_res = fixture.state.storage.reserve(0).await.unwrap();
    zero_res.written(0);
    drop(zero_res);

    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(
        fixture
            .state
            .storage
            .clone()
            .worker(fixture.state.db.clone(), stop_rx),
    );
    stop_tx.send(true).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), worker)
        .await
        .expect("worker must stop cleanly on shutdown signal")
        .unwrap();
}

#[tokio::test]
async fn maintenance_reaps_stale_uploads_expired_records_and_preserves_active() {
    let fixture = Fixture::new().await;
    let owner = fixture.user("owner").await;
    let owner_id: String = sqlx::query_scalar("SELECT id FROM users WHERE username = 'owner'")
        .fetch_one(&fixture.state.db)
        .await
        .unwrap();
    let now = db::now();
    let stale_time = now - (32 * 60 * 1000);
    let stale_key = retry_key();
    let active_key = retry_key();
    let expired_retry = format!("{}-{}", now - 90_000_000, uuid::Uuid::new_v4());
    let stale_obj = uuid::Uuid::new_v4().simple().to_string();
    let active_obj = uuid::Uuid::new_v4().simple().to_string();

    std::fs::create_dir(fixture.dir.path().join("staging").join(&stale_obj)).unwrap();
    std::fs::create_dir(fixture.dir.path().join("staging").join(&active_obj)).unwrap();

    sqlx::query(
        "INSERT INTO upload_requests(owner_id, retry_key, key_time, started_at, state, object_key)
         VALUES (?, ?, ?, ?, 'receiving', ?), (?, ?, ?, ?, 'receiving', ?), (?, ?, ?, ?, 'failed', NULL)",
    )
    .bind(&owner_id)
    .bind(&stale_key)
    .bind(now)
    .bind(stale_time)
    .bind(&stale_obj)
    .bind(&owner_id)
    .bind(&active_key)
    .bind(now)
    .bind(stale_time)
    .bind(&active_obj)
    .bind(&owner_id)
    .bind(&expired_retry)
    .bind(now - 90_000_000)
    .bind(now - 90_000_000)
    .execute(&fixture.state.db)
    .await
    .unwrap();

    sqlx::query("INSERT INTO sessions(digest, user_id, expires_at) VALUES (?, ?, ?)")
        .bind(vec![1u8; 32])
        .bind(&owner_id)
        .bind(now - 1_000)
        .execute(&fixture.state.db)
        .await
        .unwrap();

    let active_guard = fixture.state.storage.write_guard(&active_obj).await;
    force_cleanup(&fixture).await;

    // Stale unlocked upload was reaped; locked upload stayed receiving.
    assert_eq!(
        json_body(
            fixture
                .get(&format!("/api/uploads/{stale_key}"), Some(&owner))
                .await,
            StatusCode::OK
        )
        .await["state"],
        "failed"
    );
    assert!(!fixture.dir.path().join("staging").join(&stale_obj).exists());
    assert_eq!(
        json_body(
            fixture
                .get(&format!("/api/uploads/{active_key}"), Some(&owner))
                .await,
            StatusCode::OK
        )
        .await["state"],
        "receiving"
    );
    assert!(
        fixture
            .dir
            .path()
            .join("staging")
            .join(&active_obj)
            .exists()
    );

    // Expired upload_requests and expired sessions were pruned.
    let expired_uploads: i64 =
        sqlx::query_scalar("SELECT count(*) FROM upload_requests WHERE retry_key = ?")
            .bind(&expired_retry)
            .fetch_one(&fixture.state.db)
            .await
            .unwrap();
    assert_eq!(expired_uploads, 0);
    let expired_sessions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM sessions WHERE expires_at <= ?")
            .bind(now)
            .fetch_one(&fixture.state.db)
            .await
            .unwrap();
    assert_eq!(expired_sessions, 0);
    drop(active_guard);
}

#[tokio::test]
async fn upload_multipart_future_skew_and_literal_search_edge_cases() {
    let fixture = Fixture::new().await;
    let owner = fixture.user("owner").await;

    // Future-skewed Idempotency-Key (>5 minutes ahead) is rejected as expired
    let future_key = format!("{}-{}", db::now() + 10 * 60 * 1000, uuid::Uuid::new_v4());
    let skewed = fixture
        .request(upload_request(
            &owner,
            &future_key,
            Body::from(multipart(draft("a.txt", 1), &[("file-0", b"x")])),
        ))
        .await;
    assert_eq!(
        json_body(skewed, StatusCode::GONE).await["code"],
        "upload_expired"
    );

    // Quoted boundary parameter works per RFC 2046
    let quoted_req = request("POST", "/api/shares/files", Some(&owner))
        .header("idempotency-key", retry_key())
        .header(
            header::CONTENT_TYPE,
            "multipart/form-data; boundary=\"binbin\"",
        )
        .body(Body::from(multipart(
            draft("quoted.txt", 2),
            &[("file-0", b"hi")],
        )))
        .unwrap();
    assert_eq!(
        fixture.request(quoted_req).await.status(),
        StatusCode::CREATED
    );

    // Duplicate Content-Disposition, missing field name, and manifest not first
    for bad_body in [
        b"--binbin\r\nContent-Disposition: form-data; name=\"manifest\"\r\nContent-Disposition: form-data; name=\"manifest\"\r\n\r\n{}\r\n--binbin--\r\n".to_vec(),
        b"--binbin\r\nContent-Type: text/plain\r\n\r\n{}\r\n--binbin--\r\n".to_vec(),
        b"--binbin\r\nContent-Disposition: form-data; name=\"file-0\"\r\n\r\nhi\r\n--binbin--\r\n".to_vec(),
    ] {
        let resp = fixture
            .request(upload_request(&owner, &retry_key(), Body::from(bad_body)))
            .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    // Search treats '%' and '_' literally via instr(), not as SQL LIKE wildcards
    json_body(
        fixture
            .json(
                "POST",
                "/api/shares/pastes",
                Some(&owner),
                json!({"title": "100%_literal", "text": "a", "language": "text"}),
            )
            .await,
        StatusCode::CREATED,
    )
    .await;
    json_body(
        fixture
            .json(
                "POST",
                "/api/shares/pastes",
                Some(&owner),
                json!({"title": "other", "text": "b", "language": "text"}),
            )
            .await,
        StatusCode::CREATED,
    )
    .await;
    let found = json_body(
        fixture.get("/api/shares?q=%25_", Some(&owner)).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(found["total"], 1);
    assert_eq!(found["items"][0]["title"], "100%_literal");
}

#[tokio::test]
async fn share_search_paginates_with_the_same_kind_and_expiry_filters_as_the_total() {
    let fixture = Fixture::new().await;
    let owner = fixture.user("owner").await;
    let now = db::now();
    let expires = now + 60_000;
    for (index, kind, title, expiry) in [
        (1, "paste", "Sample first", Some(expires)),
        (2, "paste", "Sample last", None),
        (3, "files", "Sample files", Some(expires - 30_000)),
        (4, "paste", "Other", Some(expires - 30_000)),
        (5, "paste", "Sample expired", Some(now - 1)),
    ] {
        sqlx::query(
            "INSERT INTO shares (id, owner_id, token, title, search_title, kind, created_at, expires_at)
             SELECT ?, id, ?, ?, lower(?), ?, ?, ? FROM users WHERE username = 'owner'",
        )
        .bind(format!("{index:032x}"))
        .bind(format!("fixture-{index}"))
        .bind(title)
        .bind(title)
        .bind(kind)
        .bind(now - index)
        .bind(expiry)
        .execute(&fixture.state.db)
        .await
        .unwrap();
    }

    let path = "/api/shares?kind=paste&q=SAMPLE&limit=1";
    let first = json_body(fixture.get(path, Some(&owner)).await, StatusCode::OK).await;
    let next = first["next"].as_str().unwrap();
    let last = json_body(
        fixture
            .get(&format!("{path}&before={next}"), Some(&owner))
            .await,
        StatusCode::OK,
    )
    .await;
    for (page, title) in [(&first, "Sample first"), (&last, "Sample last")] {
        assert_eq!(page["total"], 2);
        assert_eq!(page["items"].as_array().unwrap().len(), 1);
        assert_eq!(page["items"][0]["title"], title);
        assert_eq!(
            page["nextExpiryInMs"].as_i64().unwrap() + page["serverTime"].as_i64().unwrap(),
            expires
        );
    }
    assert!(last["next"].is_null());
}

#[tokio::test]
async fn every_share_sort_paginates_in_a_stable_order() {
    let fixture = Fixture::new().await;
    let owner = fixture.user("owner").await;
    let now = db::now();
    for (index, title, expiry, opens, last_opened) in [
        (1, "beta", Some(now + 3_000), 5, Some(now - 50)),
        (2, "Alpha", None, 0, None),
        (3, "alpha", Some(now + 1_000), 2, Some(now - 10)),
        (4, "Gamma", Some(now + 2_000), 5, None),
        (5, "delta", None, 1, Some(now - 30)),
    ] {
        sqlx::query(
            "INSERT INTO shares (id, owner_id, token, title, search_title, kind, created_at, expires_at, open_count, last_opened_at)
             SELECT ?, id, ?, ?, lower(?), 'paste', ?, ?, ?, ? FROM users WHERE username = 'owner'",
        )
        .bind(format!("{index:032x}"))
        .bind(format!("fixture-{index}"))
        .bind(title)
        .bind(title)
        .bind(now - index)
        .bind(expiry)
        .bind(opens)
        .bind(last_opened)
        .execute(&fixture.state.db)
        .await
        .unwrap();
    }

    // Ties fall back to the share ID in the same direction as the sort.
    for (sort, expected) in [
        ("newest", [1, 2, 3, 4, 5]),
        ("oldest", [5, 4, 3, 2, 1]),
        ("name-asc", [2, 3, 1, 5, 4]),
        ("name-desc", [4, 5, 1, 3, 2]),
        ("expiring-soon", [3, 4, 1, 2, 5]),
        ("last-opened", [3, 5, 1, 4, 2]),
        ("most-opened", [4, 1, 3, 5, 2]),
    ] {
        let expected: Vec<String> = expected.iter().map(|id| format!("{id:032x}")).collect();
        for limit in [1, 2] {
            let mut seen = Vec::new();
            let mut before: Option<String> = None;
            loop {
                let mut path = format!("/api/shares?sort={sort}&limit={limit}");
                if let Some(cursor) = &before {
                    path.push_str(&format!("&before={cursor}"));
                }
                let page = json_body(fixture.get(&path, Some(&owner)).await, StatusCode::OK).await;
                assert_eq!(page["total"], 5, "{sort}");
                seen.extend(
                    page["items"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|item| item["id"].as_str().unwrap().to_owned()),
                );
                match page["next"].as_str() {
                    Some(next) => before = Some(next.to_owned()),
                    None => break,
                }
            }
            assert_eq!(seen, expected, "{sort} with limit {limit}");
        }
    }

    let id = format!("{:032x}", 1);
    for path in [
        "/api/shares?sort=random".to_owned(),
        format!("/api/shares?sort=name-asc&before=%25%25:{id}"),
        format!("/api/shares?sort=most-opened&before=many:{id}"),
        "/api/shares?before=1:not-a-uuid".to_owned(),
        "/api/shares?before=1".to_owned(),
    ] {
        assert_eq!(
            json_body(
                fixture.get(&path, Some(&owner)).await,
                StatusCode::BAD_REQUEST
            )
            .await["code"],
            "invalid_request",
            "{path}"
        );
    }
}

#[tokio::test]
async fn valid_logins_do_not_self_lockout_and_failed_attempts_still_throttle() {
    let fixture = Fixture::new().await;
    let _ = fixture.user("alice").await;
    for _ in 0..10 {
        let cookie = fixture.login("alice", "test password").await;
        assert!(!cookie.is_empty());
    }
    for _ in 0..8 {
        let failed = fixture
            .json(
                "POST",
                "/api/login",
                None,
                json!({"username": "alice", "password": "wrong"}),
            )
            .await;
        assert_eq!(failed.status(), StatusCode::UNAUTHORIZED);
    }
    let throttled = fixture
        .json(
            "POST",
            "/api/login",
            None,
            json!({"username": "alice", "password": "wrong"}),
        )
        .await;
    assert_eq!(
        json_body(throttled, StatusCode::TOO_MANY_REQUESTS).await["code"],
        "sign_in_rate_limited"
    );
}

#[tokio::test]
async fn password_concurrency_throttling_does_not_consume_user_attempt_budget() {
    let fixture = Fixture::new().await;
    let _ = fixture.user("alice").await;
    let permits = fixture
        .state
        .auth
        .passwords
        .clone()
        .acquire_many_owned(4)
        .await
        .unwrap();
    for _ in 0..10 {
        let busy = fixture
            .json(
                "POST",
                "/api/login",
                None,
                json!({"username": "alice", "password": "test password"}),
            )
            .await;
        let body = json_body(busy, StatusCode::TOO_MANY_REQUESTS).await;
        assert_eq!(body["code"], "sign_in_rate_limited");
        assert_eq!(body["retryable"], true);
    }
    drop(permits);
    let cookie = fixture.login("alice", "test password").await;
    assert!(!cookie.is_empty());
}

#[tokio::test]
async fn request_logs_use_route_templates_and_skip_health_and_assets() {
    let fixture = Fixture::new().await;
    let output = tempfile::NamedTempFile::new().unwrap();
    let _subscriber = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .json()
            .flatten_event(true)
            .with_span_list(false)
            .with_writer(std::sync::Arc::new(output.reopen().unwrap()))
            .finish(),
    );
    let token = auth::token();
    let private = format!("/api/public/shares/{token}/files/{}", uuid::Uuid::new_v4());
    let rejected = fixture
        .request(Request::post(&private).body(Body::empty()).unwrap())
        .await;
    assert_eq!(rejected.status(), StatusCode::FORBIDDEN);
    fixture.get(&format!("/s/{token}"), None).await;
    fixture.get(&format!("/api/unknown/{token}"), None).await;
    fixture.get("/healthz", None).await;
    fixture.get("/readyz", None).await;
    fixture.get("/assets/index.js", None).await;

    let logs = std::fs::read_to_string(output.path()).unwrap();
    assert!(!logs.contains(&token));
    let events: Vec<Value> = logs
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let access: Vec<_> = events
        .iter()
        .filter(|event| event["event"] == "http.request")
        .collect();
    assert_eq!(access.len(), 3);
    assert_eq!(
        access[0]["span"]["path"],
        "/api/public/shares/{token}/files/{entry_id}"
    );
    assert_eq!(access[0]["span"]["method"], "POST");
    assert_eq!(access[0]["status"], 403);
    assert_eq!(access[1]["span"]["path"], "/s/{token}");
    assert_eq!(access[2]["span"]["path"], "unmatched");
    let denial = events
        .iter()
        .find(|event| event["event"] == "security.origin_mismatch")
        .unwrap();
    assert!(denial["span"]["request_id"].is_string());
    assert_eq!(denial["span"], access[0]["span"]);
}

#[tokio::test]
async fn file_previews_preserve_bytes_and_apply_content_specific_headers() {
    let fixture = Fixture::new().await;
    let owner = fixture.user("owner").await;
    let files: [(&str, &[u8], &str); 9] = [
        (
            "page.html",
            b"<!doctype html><p>Hello</p>",
            "text/html; charset=utf-8",
        ),
        ("icon.svg", b"<svg></svg>", "image/svg+xml"),
        ("doc.pdf", b"%PDF-1.4", "application/pdf"),
        ("clip.mp4", b"\x00\x00\x00\x18ftypmp42", "video/mp4"),
        ("sound.mp3", b"ID3\x03\x00", "audio/mpeg"),
        ("note.txt", b"hello", "text/plain; charset=utf-8"),
        ("app.ts", b"export {}", "text/plain; charset=utf-8"),
        ("Dockerfile", b"FROM scratch", "text/plain; charset=utf-8"),
        ("archive.zip", b"zip bytes", "application/octet-stream"),
    ];
    let mut entries = Vec::new();
    let mut parts = Vec::new();
    for (index, (path, body, _)) in files.iter().enumerate() {
        let part = format!("file-{index}");
        entries.push(json!({"path": path, "kind": "file", "part": part, "size": body.len()}));
        parts.push((part, *body));
    }
    let parts: Vec<_> = parts
        .iter()
        .map(|(name, body)| (name.as_str(), *body))
        .collect();
    let share = json_body(
        fixture
            .request(upload_request(
                &owner,
                &retry_key(),
                Body::from(multipart(
                    json!({"title": "Media bundle", "entries": entries}),
                    &parts,
                )),
            ))
            .await,
        StatusCode::CREATED,
    )
    .await;
    let public = public_path(&share);
    let meta = json_body(fixture.get(&public, None).await, StatusCode::OK).await;
    let entries = meta["entries"].as_array().unwrap();
    let file_url = |name: &str| {
        let id = entries.iter().find(|item| item["path"] == name).unwrap()["id"]
            .as_str()
            .unwrap();
        format!("{public}/files/{id}")
    };

    for (name, body, mime) in files {
        let response = fixture.get(&file_url(name), None).await;
        let headers = response.headers();
        assert_eq!(response.status(), StatusCode::OK, "{name}");
        assert_eq!(headers[header::CONTENT_TYPE], mime, "{name}");
        assert_eq!(headers[header::ACCEPT_RANGES], "bytes", "{name}");
        assert_eq!(
            headers[header::CONTENT_LENGTH],
            body.len().to_string(),
            "{name}"
        );
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        let disposition = headers[header::CONTENT_DISPOSITION].to_str().unwrap();
        let csp = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
        if mime == "application/octet-stream" {
            assert!(disposition.starts_with("attachment;"));
        } else {
            assert!(disposition.starts_with("inline;"));
            if mime == "application/pdf" {
                assert!(!csp.starts_with("sandbox;"));
                assert!(csp.contains("object-src 'self'"));
            } else if mime.starts_with("video/") || mime.starts_with("audio/") {
                assert!(!csp.starts_with("sandbox;"));
                assert!(csp.contains("default-src 'none'"));
                assert!(csp.contains("media-src 'self'"));
                assert!(csp.contains("object-src 'none'"));
                assert!(csp.contains("frame-ancestors 'none'"));
                assert!(csp.contains("base-uri 'none'"));
                assert!(csp.contains("form-action 'none'"));
            } else {
                assert!(csp.starts_with("sandbox;"));
                assert!(csp.contains("default-src 'none'"));
            }
        }
        assert_eq!(
            to_bytes(response.into_body(), 4096).await.unwrap(),
            body,
            "{name}"
        );
    }

    let forced = fixture
        .get(&format!("{}?download=1", file_url("page.html")), None)
        .await;
    assert_eq!(forced.status(), StatusCode::OK);
    assert_eq!(forced.headers()[header::ACCEPT_RANGES], "bytes");
    assert_eq!(
        forced.headers()[header::CONTENT_TYPE],
        "application/octet-stream"
    );
    assert!(
        forced.headers()[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .starts_with("attachment;")
    );
    assert_eq!(
        to_bytes(forced.into_body(), 4096).await.unwrap(),
        files[0].1
    );
}

#[tokio::test]
async fn file_downloads_support_byte_ranges() {
    let fixture = Fixture::new().await;
    let owner = fixture.user("owner").await;
    let payload: Vec<u8> = (0..100u8).collect();
    let audio_payload: Vec<u8> = (0..64u8).map(|i| i.wrapping_mul(3)).collect();
    let share = json_body(
        fixture
            .request(upload_request(
                &owner,
                &retry_key(),
                Body::from(multipart(
                    json!({
                        "title": "Range bundle",
                        "entries": [
                            {"path": "clip.mp4", "kind": "file", "part": "file-0", "size": payload.len()},
                            {"path": "sound.mp3", "kind": "file", "part": "file-1", "size": audio_payload.len()},
                            {"path": "empty.bin", "kind": "file", "part": "file-2", "size": 0}
                        ]
                    }),
                    &[
                        ("file-0", payload.as_slice()),
                        ("file-1", audio_payload.as_slice()),
                        ("file-2", b""),
                    ],
                )),
            ))
            .await,
        StatusCode::CREATED,
    )
    .await;
    let public = public_path(&share);
    let meta = json_body(fixture.get(&public, None).await, StatusCode::OK).await;
    let entries = meta["entries"].as_array().unwrap();
    let file_url = |name: &str| {
        let id = entries.iter().find(|item| item["path"] == name).unwrap()["id"]
            .as_str()
            .unwrap();
        format!("{public}/files/{id}")
    };
    let clip = file_url("clip.mp4");
    let sound = file_url("sound.mp3");
    let empty = file_url("empty.bin");

    // HEAD ignores satisfiable and unsatisfiable Range headers and advertises full Content-Length.
    for (url, range, expected_len) in [
        (&clip, "bytes=10-19", "100"),
        (&clip, "bytes=100-", "100"),
        (&empty, "bytes=0-0", "0"),
    ] {
        let head = fixture
            .request(
                request("HEAD", url, None)
                    .header(header::RANGE, range)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(head.status(), StatusCode::OK, "{url} {range}");
        assert_eq!(head.headers()[header::ACCEPT_RANGES], "bytes");
        assert_eq!(head.headers()[header::CONTENT_LENGTH], expected_len);
        assert!(head.headers().get(header::CONTENT_RANGE).is_none());
        assert!(to_bytes(head.into_body(), 16).await.unwrap().is_empty());
    }

    // Satisfiable byte ranges return 206 Partial Content with matching slices and security headers.
    for (range, expected_cr, slice) in [
        ("bytes=0-", "bytes 0-99/100", &payload[0..100]),
        ("bytes=0-0", "bytes 0-0/100", &payload[0..1]),
        ("bytes=20-39", "bytes 20-39/100", &payload[20..40]),
        ("bytes=80-999", "bytes 80-99/100", &payload[80..100]),
        ("bytes=-15", "bytes 85-99/100", &payload[85..100]),
        ("bytes=-500", "bytes 0-99/100", &payload[0..100]),
    ] {
        let response = fixture
            .request(
                request("GET", &clip, None)
                    .header(header::RANGE, range)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT, "{range}");
        let headers = response.headers();
        assert_eq!(headers[header::CONTENT_TYPE], "video/mp4");
        assert!(
            headers[header::CONTENT_DISPOSITION]
                .to_str()
                .unwrap()
                .starts_with("inline;")
        );
        assert_eq!(headers[header::ACCEPT_RANGES], "bytes");
        assert_eq!(headers[header::CONTENT_RANGE], expected_cr);
        assert_eq!(headers[header::CONTENT_LENGTH], slice.len().to_string());
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
        let csp = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
        assert!(!csp.starts_with("sandbox;"));
        assert!(csp.contains("media-src 'self'"));
        assert_eq!(
            to_bytes(response.into_body(), 256).await.unwrap().as_ref(),
            slice,
            "{range}"
        );
    }

    // Audio previews also serve 206 Partial Content with the non-sandboxed media CSP.
    let audio_range = fixture
        .request(
            request("GET", &sound, None)
                .header(header::RANGE, "bytes=16-47")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(audio_range.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(audio_range.headers()[header::CONTENT_TYPE], "audio/mpeg");
    assert_eq!(
        audio_range.headers()[header::CONTENT_RANGE],
        "bytes 16-47/64"
    );
    assert!(
        !audio_range.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .starts_with("sandbox;")
    );
    assert_eq!(
        to_bytes(audio_range.into_body(), 256)
            .await
            .unwrap()
            .as_ref(),
        &audio_payload[16..48]
    );

    // Forced download also supports partial ranges.
    let download_range = fixture
        .request(
            request("GET", &format!("{clip}?download=1"), None)
                .header(header::RANGE, "bytes=10-19")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(download_range.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        download_range.headers()[header::CONTENT_TYPE],
        "application/octet-stream"
    );
    assert!(
        download_range.headers()[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .starts_with("attachment;")
    );
    assert_eq!(
        download_range.headers()[header::CONTENT_RANGE],
        "bytes 10-19/100"
    );
    assert_eq!(
        to_bytes(download_range.into_body(), 256)
            .await
            .unwrap()
            .as_ref(),
        &payload[10..20]
    );

    // Unsatisfiable ranges return 416 with Content-Range, security headers, and JSON error intact.
    for range in ["bytes=100-", "bytes=100-120", "bytes=-0"] {
        let response = fixture
            .request(
                request("GET", &clip, None)
                    .header(header::RANGE, range)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(
            response.headers()[header::CONTENT_RANGE],
            "bytes */100",
            "{range}"
        );
        assert_eq!(
            response.headers()[header::ACCEPT_RANGES],
            "bytes",
            "{range}"
        );
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            response.headers()[header::X_CONTENT_TYPE_OPTIONS],
            "nosniff"
        );
        let body = json_body(response, StatusCode::RANGE_NOT_SATISFIABLE).await;
        assert_eq!(body["code"], "range_not_satisfiable");
    }

    // Invalid, multi-range, unknown-unit, or If-Range requests fall back to 200 OK.
    for range in ["bytes=50-10", "bytes=0-5, 10-15", "items=0-5", "bytes=-"] {
        let response = fixture
            .request(
                request("GET", &clip, None)
                    .header(header::RANGE, range)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK, "{range}");
        assert!(response.headers().get(header::CONTENT_RANGE).is_none());
        assert_eq!(
            to_bytes(response.into_body(), 256).await.unwrap().as_ref(),
            payload.as_slice(),
            "{range}"
        );
    }
    let if_range = fixture
        .request(
            request("GET", &clip, None)
                .header(header::RANGE, "bytes=0-9")
                .header(header::IF_RANGE, "\"v1\"")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(if_range.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(if_range.into_body(), 256).await.unwrap().as_ref(),
        payload.as_slice()
    );

    // Empty files return 200 without Range and 416 with bytes */0 for any valid range.
    let empty_ok = fixture.get(&empty, None).await;
    assert_eq!(empty_ok.status(), StatusCode::OK);
    assert_eq!(empty_ok.headers()[header::ACCEPT_RANGES], "bytes");
    assert_eq!(empty_ok.headers()[header::CONTENT_LENGTH], "0");
    assert!(to_bytes(empty_ok.into_body(), 16).await.unwrap().is_empty());

    let empty_range = fixture
        .request(
            request("GET", &empty, None)
                .header(header::RANGE, "bytes=0-0")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(empty_range.headers()[header::ACCEPT_RANGES], "bytes");
    assert_eq!(empty_range.headers()[header::CONTENT_RANGE], "bytes */0");
    assert_eq!(empty_range.headers()[header::CACHE_CONTROL], "no-store");
    let body = json_body(empty_range, StatusCode::RANGE_NOT_SATISFIABLE).await;
    assert_eq!(body["code"], "range_not_satisfiable");
}

#[tokio::test]
async fn multi_chunk_byte_ranges_stream_across_chunks_and_manage_read_guards() {
    let fixture = Fixture::with_limits(256 * 1024, 12).await;
    let owner = fixture.user("owner").await;
    let payload: Vec<u8> = (0..(192 * 1024))
        .map(|i| ((i * 31 + 17) % 251) as u8)
        .collect();
    let share = json_body(
        fixture
            .request(upload_request(
                &owner,
                &retry_key(),
                Body::from(multipart(
                    draft("movie.webm", payload.len()),
                    &[("file-0", payload.as_slice())],
                )),
            ))
            .await,
        StatusCode::CREATED,
    )
    .await;
    let id = share["id"].as_str().unwrap();
    let object = fixture.dir.path().join("objects").join(id);
    let public = public_path(&share);
    let meta = json_body(fixture.get(&public, None).await, StatusCode::OK).await;
    let entry_id = meta["entries"][0]["id"].as_str().unwrap();
    let movie = format!("{public}/files/{entry_id}");

    // Mid-file, open-ended, and suffix ranges that cross the 64 KiB reader chunk size.
    for (range, expected_cr, slice) in [
        (
            "bytes=70000-150000",
            "bytes 70000-150000/196608",
            &payload[70_000..=150_000],
        ),
        (
            "bytes=140000-",
            "bytes 140000-196607/196608",
            &payload[140_000..],
        ),
        (
            "bytes=-70000",
            "bytes 126608-196607/196608",
            &payload[126_608..],
        ),
    ] {
        let response = fixture
            .request(
                request("GET", &movie, None)
                    .header(header::RANGE, range)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT, "{range}");
        assert_eq!(response.headers()[header::CONTENT_RANGE], expected_cr);
        assert_eq!(
            response.headers()[header::CONTENT_LENGTH],
            slice.len().to_string()
        );
        assert_eq!(
            to_bytes(response.into_body(), 256 * 1024)
                .await
                .unwrap()
                .as_ref(),
            slice,
            "{range}"
        );
    }

    // Hold a 206 stream open across share deletion, and also verify a 416 does not leak a guard.
    let partial = fixture
        .request(
            request("GET", &movie, None)
                .header(header::RANGE, "bytes=70000-150000")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(partial.status(), StatusCode::PARTIAL_CONTENT);
    let rejected = fixture
        .request(
            request("GET", &movie, None)
                .header(header::RANGE, "bytes=999999-")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(rejected.status(), StatusCode::RANGE_NOT_SATISFIABLE);

    let deleted = fixture
        .json(
            "DELETE",
            &format!("/api/shares/{id}"),
            Some(&owner),
            Value::Null,
        )
        .await;
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    force_cleanup(&fixture).await;
    assert!(object.exists());

    // Consuming the 206 stream releases the read guard even if the 416 response is still alive.
    let streamed = to_bytes(partial.into_body(), 256 * 1024).await.unwrap();
    assert_eq!(streamed.as_ref(), &payload[70_000..=150_000]);
    force_cleanup(&fixture).await;
    assert!(!object.exists());
    drop(rejected);
}

#[tokio::test]
async fn rename_share_validates_updates_search_and_isolates_owners() {
    let fixture = Fixture::new().await;
    let alice = fixture.user("alice").await;
    let bob = fixture.user("bob").await;
    let share = json_body(
        fixture
            .json(
                "POST",
                "/api/shares/pastes",
                Some(&alice),
                json!({"title": "Original name", "text": "hello", "language": "text"}),
            )
            .await,
        StatusCode::CREATED,
    )
    .await;
    let route = format!("/api/shares/{}", share["id"].as_str().unwrap());

    assert_eq!(
        fixture.get(&route, None).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        fixture.get(&route, Some(&bob)).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        fixture
            .json("PATCH", &route, None, json!({"title": "Private share"}))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        fixture
            .json("PATCH", &route, Some(&bob), json!({"title": "Other owner"}))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    let stale = fixture
        .request(
            request("PATCH", &route, Some(&alice))
                .header("x-binbin-owner", "stale-owner")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"title":"Stale workspace"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(
        json_body(stale, StatusCode::CONFLICT).await["code"],
        "session_changed"
    );

    for bad in ["", "   ", "bad\nname", &"a".repeat(121)] {
        let rejected = fixture
            .json("PATCH", &route, Some(&alice), json!({"title": bad}))
            .await;
        assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
    }
    assert_eq!(
        fixture
            .json(
                "PATCH",
                &route,
                Some(&alice),
                json!({"title": "a".repeat(4096)})
            )
            .await
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );

    let renamed = json_body(
        fixture
            .json(
                "PATCH",
                &route,
                Some(&alice),
                json!({"title": "  Renamed Über Share  "}),
            )
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(renamed["title"], "Renamed Über Share");
    assert_eq!(renamed["id"], share["id"]);
    assert_eq!(renamed["url"], share["url"]);
    let reread = json_body(fixture.get(&route, Some(&alice)).await, StatusCode::OK).await;
    assert_eq!(reread, renamed);

    let search = json_body(
        fixture.get("/api/shares?q=%C3%BCber", Some(&alice)).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(search["total"], 1);
    assert_eq!(search["items"][0]["title"], "Renamed Über Share");

    let old_search = json_body(
        fixture.get("/api/shares?q=original", Some(&alice)).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(old_search["total"], 0);

    let public = json_body(
        fixture.get(&public_path(&share), None).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(public["title"], "Renamed Über Share");
}

#[tokio::test]
async fn waiting_for_a_concurrent_write_cannot_revive_an_expired_share() {
    let fixture = Fixture::new().await;
    let owner = fixture.user("owner").await;
    let share = json_body(
        fixture
            .json(
                "POST",
                "/api/shares/pastes",
                Some(&owner),
                json!({"text": "expires while the edit waits", "language": "text"}),
            )
            .await,
        StatusCode::CREATED,
    )
    .await;
    let id = share["id"].as_str().unwrap();
    let expires_at = db::now() + 500;
    sqlx::query("UPDATE shares SET expires_at = ? WHERE id = ?")
        .bind(expires_at)
        .bind(id)
        .execute(&fixture.state.db)
        .await
        .unwrap();
    let writer = fixture
        .state
        .db
        .begin_with("BEGIN IMMEDIATE")
        .await
        .unwrap();
    let route = format!("/api/shares/{id}");
    let mut edit =
        std::pin::pin!(fixture.json("PATCH", &route, Some(&owner), json!({"expiresIn": "never"}),));
    let wait = std::time::Duration::from_millis((expires_at - db::now()).max(0) as u64 + 25);
    assert!(tokio::time::timeout(wait, edit.as_mut()).await.is_err());

    let public = public_path(&share);
    assert_eq!(
        fixture.get(&public, None).await.status(),
        StatusCode::NOT_FOUND
    );
    writer.rollback().await.unwrap();
    assert_eq!(edit.await.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        fixture.get(&public, None).await.status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn upgrading_v0_2_0_preserves_existing_share_links() {
    use sqlx::{Connection, SqliteConnection, migrate::Migrate, sqlite::SqliteConnectOptions};

    let dir = tempfile::tempdir().unwrap();
    let mut legacy = SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(dir.path().join("binbin.sqlite3"))
            .create_if_missing(true),
    )
    .await
    .unwrap();
    legacy.ensure_migrations_table().await.unwrap();
    let migrator = sqlx::migrate!();
    for migration in migrator
        .iter()
        .take_while(|migration| migration.version <= 3)
    {
        legacy.apply(migration).await.unwrap();
    }
    let password = auth::hash_password("test password".to_owned())
        .await
        .unwrap();
    sqlx::query("INSERT INTO users VALUES ('legacy-owner', 'owner', ?)")
        .bind(password)
        .execute(&mut legacy)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO shares (id, owner_id, token, title, search_title, kind, created_at, line_count)
         VALUES ('legacy-share', 'legacy-owner', 'legacy-token', 'Legacy paste', 'legacy paste', 'paste', 1, 1)",
    )
    .execute(&mut legacy)
    .await
    .unwrap();
    sqlx::query("INSERT INTO pastes VALUES ('legacy-share', 'before upgrade', 'text')")
        .execute(&mut legacy)
        .await
        .unwrap();
    legacy.close().await.unwrap();

    let fixture = Fixture::in_dir(dir, 4096, 12).await;
    let owner = fixture.login("owner", "test password").await;
    let response = json_body(
        fixture.get("/api/shares", Some(&owner)).await,
        StatusCode::OK,
    )
    .await;
    let share = &response["items"][0];
    assert_eq!(share["url"], format!("{ORIGIN}/s/legacy-token"));
    assert!(share["expiresAt"].is_null());
    assert_eq!(share["openCount"], 0);
    assert!(share["lastOpenedAt"].is_null());

    let public = json_body(fixture.get(&public_path(share), None).await, StatusCode::OK).await;
    assert_eq!(public["text"], "before upgrade");
    let response = json_body(
        fixture.get("/api/shares", Some(&owner)).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(response["items"][0]["openCount"], 1);
}

#[tokio::test]
async fn shares_expire_immediately_and_maintenance_deletes_them() {
    let fixture = Fixture::new().await;
    let owner = fixture.user("owner").await;
    let hour = 60 * 60 * 1000;

    let never = json_body(
        fixture
            .json(
                "POST",
                "/api/shares/pastes",
                Some(&owner),
                json!({"title": "Kept", "text": "hello", "language": "text"}),
            )
            .await,
        StatusCode::CREATED,
    )
    .await;
    assert!(never["expiresAt"].is_null());
    let rejected = fixture
        .json(
            "POST",
            "/api/shares/pastes",
            Some(&owner),
            json!({"text": "hello", "language": "text", "expiresIn": "2y"}),
        )
        .await;
    assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);

    let paste = json_body(
        fixture
            .json(
                "POST",
                "/api/shares/pastes",
                Some(&owner),
                json!({"title": "Soon", "text": "bye", "language": "text", "expiresIn": "1h"}),
            )
            .await,
        StatusCode::CREATED,
    )
    .await;
    let created = paste["createdAt"].as_i64().unwrap();
    assert_eq!(paste["expiresAt"].as_i64().unwrap(), created + hour);

    let file_retry_key = retry_key();
    let files = json_body(
        fixture
            .request(upload_request(
                &owner,
                &file_retry_key,
                Body::from(multipart(
                    json!({"title": "Files", "expiresIn": "7d", "entries": [
                        {"path": "a.txt", "kind": "file", "part": "file-0", "size": 5}
                    ]}),
                    &[("file-0", b"hello")],
                )),
            ))
            .await,
        StatusCode::CREATED,
    )
    .await;
    let files_created = files["createdAt"].as_i64().unwrap();
    assert_eq!(
        files["expiresAt"].as_i64().unwrap(),
        files_created + 7 * 24 * hour
    );
    let upload_status = format!("/api/uploads/{file_retry_key}");
    let committed = json_body(
        fixture.get(&upload_status, Some(&owner)).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(committed["state"], "committed");
    assert_eq!(committed["share"]["expiresAt"], files["expiresAt"]);
    let public_files = json_body(
        fixture.get(&public_path(&files), Some(&owner)).await,
        StatusCode::OK,
    )
    .await;
    let entry = public_files["entries"][0]["id"].as_str().unwrap();
    let file_path = format!("{}/files/{entry}", public_path(&files));

    for (query, expected) in [
        ("limit=1", created + hour),
        ("kind=files", files_created + 7 * 24 * hour),
    ] {
        let before = db::now();
        let list = json_body(
            fixture
                .get(&format!("/api/shares?{query}"), Some(&owner))
                .await,
            StatusCode::OK,
        )
        .await;
        let remaining = list["nextExpiryInMs"].as_i64().unwrap();
        assert!((expected - db::now()..=expected - before).contains(&remaining));
    }
    let never_list = json_body(
        fixture
            .get("/api/shares?kind=paste&q=kept", Some(&owner))
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(never_list["total"], 1);
    assert!(never_list["nextExpiryInMs"].is_null());

    // Editing keeps the expiry unless a new preset is chosen.
    let route = format!("/api/shares/{}", paste["id"].as_str().unwrap());
    let renamed = json_body(
        fixture
            .json("PATCH", &route, Some(&owner), json!({"title": "Renamed"}))
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(renamed["expiresAt"], paste["expiresAt"]);
    let extended = json_body(
        fixture
            .json("PATCH", &route, Some(&owner), json!({"expiresIn": "30d"}))
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(extended["title"], "Renamed");
    assert!(extended["expiresAt"].as_i64().unwrap() >= created + 30 * 24 * hour);
    let cleared = json_body(
        fixture
            .json("PATCH", &route, Some(&owner), json!({"expiresIn": "never"}))
            .await,
        StatusCode::OK,
    )
    .await;
    assert!(cleared["expiresAt"].is_null());
    assert_eq!(
        fixture
            .json("PATCH", &route, Some(&owner), json!({}))
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );

    // Expire both shares without running maintenance.
    sqlx::query("UPDATE shares SET expires_at = ? WHERE id IN (?, ?)")
        .bind(db::now() - 1)
        .bind(paste["id"].as_str())
        .bind(files["id"].as_str())
        .execute(&fixture.state.db)
        .await
        .unwrap();
    for path in [
        public_path(&paste),
        public_path(&files),
        file_path.clone(),
        format!("{file_path}?download=1"),
        format!("{}/archive.zip", public_path(&files)),
    ] {
        assert_eq!(
            fixture.get(&path, None).await.status(),
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    let list = json_body(
        fixture.get("/api/shares", Some(&owner)).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(list["total"], 1);
    assert_eq!(list["items"][0]["id"], never["id"]);
    assert!(list["nextExpiryInMs"].is_null());
    let revoked = json_body(
        fixture.get(&upload_status, Some(&owner)).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(revoked["state"], "revoked");
    assert_eq!(
        fixture.get(&route, Some(&owner)).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        fixture
            .json("PATCH", &route, Some(&owner), json!({"expiresIn": "1d"}))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );

    let objects = fixture
        .dir
        .path()
        .join("objects")
        .join(files["id"].as_str().unwrap());
    assert!(objects.exists());
    force_cleanup(&fixture).await;
    let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM shares")
        .fetch_one(&fixture.state.db)
        .await
        .unwrap();
    assert_eq!(remaining, 1);
    assert!(!objects.exists());
}

#[tokio::test]
async fn opens_are_counted_for_everyone_but_the_owner() {
    let fixture = Fixture::new().await;
    let owner = fixture.user("owner").await;
    let friend = fixture.user("friend").await;
    let share = json_body(
        fixture
            .json(
                "POST",
                "/api/shares/pastes",
                Some(&owner),
                json!({"text": "hello", "language": "text"}),
            )
            .await,
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(share["openCount"], 0);
    assert!(share["lastOpenedAt"].is_null());
    let path = public_path(&share);
    let raw = format!("{}/raw", share["url"].as_str().unwrap().replace(ORIGIN, ""));

    for path in [&path, &raw] {
        let response = fixture
            .request(request("HEAD", path, None).body(Body::empty()).unwrap())
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(to_bytes(response.into_body(), 1).await.unwrap().is_empty());
    }

    let own = json_body(fixture.get(&path, Some(&owner)).await, StatusCode::OK).await;
    assert!(own.get("openCount").is_none());
    assert!(own.get("lastOpenedAt").is_none());
    let listed = json_body(
        fixture.get("/api/shares", Some(&owner)).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(listed["items"][0]["openCount"], 0);
    assert!(listed["items"][0]["lastOpenedAt"].is_null());

    let before = db::now();
    json_body(fixture.get(&path, None).await, StatusCode::OK).await;
    json_body(fixture.get(&path, Some(&friend)).await, StatusCode::OK).await;
    sqlx::query("UPDATE sessions SET expires_at = 0")
        .execute(&fixture.state.db)
        .await
        .unwrap();
    json_body(fixture.get(&path, Some(&owner)).await, StatusCode::OK).await;
    let owner = fixture.login("owner", "test password").await;
    let listed = json_body(
        fixture.get("/api/shares", Some(&owner)).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(listed["items"][0]["openCount"], 3);
    assert!(listed["items"][0]["lastOpenedAt"].as_i64().unwrap() >= before);
}

#[tokio::test]
async fn share_reads_do_not_wait_for_a_busy_analytics_write() {
    use tokio::time::{Duration, timeout};

    let fixture = Fixture::new().await;
    let owner = fixture.user("owner").await;
    let share = json_body(
        fixture
            .json(
                "POST",
                "/api/shares/pastes",
                Some(&owner),
                json!({"text": "hello", "language": "text"}),
            )
            .await,
        StatusCode::CREATED,
    )
    .await;
    let path = public_path(&share);
    let writer = fixture
        .state
        .db
        .begin_with("BEGIN IMMEDIATE")
        .await
        .unwrap();
    let mut opens = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let app = fixture.app.clone();
        let request = request("GET", &path, None).body(Body::empty()).unwrap();
        opens.spawn(async move { app.oneshot(request).await.unwrap() });
    }
    let responses = timeout(Duration::from_secs(2), opens.join_all())
        .await
        .expect("public reads should finish while a writer holds the database lock");
    for response in responses {
        let body = json_body(response, StatusCode::OK).await;
        assert_eq!(body["text"], "hello");
    }
    let head = request("HEAD", &path, None).body(Body::empty()).unwrap();
    let response = timeout(Duration::from_secs(2), fixture.request(head))
        .await
        .expect("open tracking should leave connections available for new reads");
    writer.rollback().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn share_pages_carry_link_preview_tags() {
    let fixture = Fixture::new().await;
    std::fs::write(
        fixture.dir.path().join("index.html"),
        "<!doctype html><html><head><title>Binbin</title></head><body></body></html>",
    )
    .unwrap();
    let owner = fixture.user("owner").await;
    let share = json_body(
        fixture
            .json(
                "POST",
                "/api/shares/pastes",
                Some(&owner),
                json!({"title": "<Tom's notes>", "text": "a\nb\nc", "language": "text"}),
            )
            .await,
        StatusCode::CREATED,
    )
    .await;
    let page = share["url"].as_str().unwrap().replace(ORIGIN, "");

    for path in [page.clone(), format!("{page}/")] {
        let response = fixture.get(&path, None).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/html; charset=utf-8"
        );
        let html = String::from_utf8(
            to_bytes(response.into_body(), 100_000)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(html.contains("<title>&lt;Tom&#39;s notes&gt; · Binbin</title>"));
        assert!(html.contains(r#"<meta property="og:title" content="&lt;Tom&#39;s notes&gt;" />"#));
        assert!(html.contains(r#"<meta property="og:description" content="Paste · 3 lines" />"#));
    }
    // Fetching the page for a preview is not an open.
    let listed = json_body(
        fixture.get("/api/shares", Some(&owner)).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(listed["items"][0]["openCount"], 0);

    let content = [0; 1024];
    let files = json_body(
        fixture
            .request(upload_request(
                &owner,
                &retry_key(),
                Body::from(multipart(
                    draft("data.bin", content.len()),
                    &[("file-0", &content)],
                )),
            ))
            .await,
        StatusCode::CREATED,
    )
    .await;
    let file_page = files["url"].as_str().unwrap().replace(ORIGIN, "");
    let response = fixture.get(&file_page, None).await;
    assert_eq!(response.status(), StatusCode::OK);
    let html = to_bytes(response.into_body(), 100_000).await.unwrap();
    assert!(
        std::str::from_utf8(&html)
            .unwrap()
            .contains(r#"<meta property="og:description" content="1 file · 1 KiB" />"#)
    );

    sqlx::query("UPDATE shares SET expires_at = 1")
        .execute(&fixture.state.db)
        .await
        .unwrap();
    for path in [page, file_page, "/s/unknown-token".to_owned()] {
        let html = to_bytes(fixture.get(&path, None).await.into_body(), 100_000)
            .await
            .unwrap();
        assert_eq!(
            &html[..],
            b"<!doctype html><html><head><title>Binbin</title></head><body></body></html>"
        );
    }
}

#[tokio::test]
async fn raw_pastes_are_plain_text_and_count_as_opens() {
    let fixture = Fixture::new().await;
    let owner = fixture.user("owner").await;
    let text = "<script>alert(1)</script>\nÜber\n";
    let share = json_body(
        fixture
            .json(
                "POST",
                "/api/shares/pastes",
                Some(&owner),
                json!({"text": text, "language": "html"}),
            )
            .await,
        StatusCode::CREATED,
    )
    .await;
    let raw = format!("{}/raw", share["url"].as_str().unwrap().replace(ORIGIN, ""));

    let own = fixture.get(&raw, Some(&owner)).await;
    assert_eq!(own.status(), StatusCode::OK);
    let response = fixture.get(&raw, None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/plain; charset=utf-8"
    );
    assert_eq!(
        response.headers()[header::X_CONTENT_TYPE_OPTIONS],
        "nosniff"
    );
    assert!(
        response.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .starts_with("sandbox")
    );
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let body = to_bytes(response.into_body(), 10_000).await.unwrap();
    assert_eq!(&body[..], text.as_bytes());
    let listed = json_body(
        fixture.get("/api/shares", Some(&owner)).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(listed["items"][0]["openCount"], 1);

    let files = json_body(
        fixture
            .request(upload_request(
                &owner,
                &retry_key(),
                Body::from(multipart(draft("a.txt", 1), &[("file-0", b"a")])),
            ))
            .await,
        StatusCode::CREATED,
    )
    .await;
    let files_raw = format!("{}/raw", files["url"].as_str().unwrap().replace(ORIGIN, ""));
    assert_eq!(
        fixture.get(&files_raw, None).await.status(),
        StatusCode::NOT_FOUND
    );
    sqlx::query("UPDATE shares SET expires_at = 1")
        .execute(&fixture.state.db)
        .await
        .unwrap();
    assert_eq!(
        fixture.get(&raw, None).await.status(),
        StatusCode::NOT_FOUND
    );
}
