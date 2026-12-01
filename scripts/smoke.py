"""Exercise a fresh Compose volume and the public API from outside the container."""

import http.cookiejar
import json
import os
import re
import shutil
import subprocess
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
import zipfile

ORIGIN = os.environ["BINBIN_PUBLIC_URL"]
PASSWORD = "container-smoke-test"
BROWSER = urllib.request.build_opener(
    urllib.request.HTTPCookieProcessor(http.cookiejar.CookieJar())
)
PAYLOAD_SIZE = int(os.environ.get("BINBIN_SMOKE_FILE_BYTES", "1048576"))
FILE_NAME = "handoff/assets/café.bin"
PAYLOAD_CHUNK = b"x" * (64 * 1024)


def compose(*args, **kwargs):
    return subprocess.run(["docker", "compose", *args], check=True, **kwargs)


def call(path, *, public=False, method="GET", data=None, headers=None):
    if isinstance(data, dict):
        data = json.dumps(data).encode()
        headers = {"Content-Type": "application/json", **(headers or {})}
    request = urllib.request.Request(
        ORIGIN + path, data=data, method=method, headers={"Origin": ORIGIN, **(headers or {})}
    )
    opener = urllib.request.urlopen if public else BROWSER.open
    return opener(request, timeout=60)


def payload():
    for _ in range(PAYLOAD_SIZE // len(PAYLOAD_CHUNK)):
        yield PAYLOAD_CHUNK
    if PAYLOAD_SIZE % len(PAYLOAD_CHUNK):
        yield PAYLOAD_CHUNK[: PAYLOAD_SIZE % len(PAYLOAD_CHUNK)]


def verify_payload(source):
    total = 0
    while chunk := source.read(len(PAYLOAD_CHUNK)):
        assert chunk == PAYLOAD_CHUNK[: len(chunk)], "Unexpected download bytes"
        total += len(chunk)
    assert total == PAYLOAD_SIZE


def ready():
    for _ in range(60):
        try:
            with call("/readyz", public=True) as response:
                if response.status == 204:
                    return
        except OSError:
            time.sleep(0.5)
    raise RuntimeError("The container did not become ready")


def share_path(share):
    return urllib.parse.urlsplit(share["url"]).path


def metadata_path(share):
    return "/api/public/shares/" + share_path(share).rsplit("/", 1)[1]


def verify_public(paste, files):
    paste_path = metadata_path(paste)
    file_path = metadata_path(files)
    with call(paste_path, public=True) as response:
        assert response.headers["Cache-Control"] == "no-store"
        assert json.load(response)["text"] == "persistent paste\nline two"
    with call(share_path(paste) + "/raw", public=True) as response:
        assert response.headers["Content-Type"] == "text/plain; charset=utf-8"
        assert response.read() == b"persistent paste\nline two"
    with call(file_path, public=True) as response:
        entries = json.load(response)["entries"]
    entry = next(entry for entry in entries if entry["path"] == FILE_NAME)
    with call(file_path + "/files/" + entry["id"], public=True) as response:
        assert response.headers["Content-Disposition"].endswith("filename*=UTF-8''caf%C3%A9.bin")
        verify_payload(response)
    start = time.monotonic()
    with tempfile.TemporaryFile() as output:
        with call(file_path + "/archive.zip", public=True) as response:
            assert response.headers["Content-Type"] == "application/zip"
            shutil.copyfileobj(response, output, length=len(PAYLOAD_CHUNK))
        with zipfile.ZipFile(output) as archive:
            assert archive.getinfo("handoff/empty/").is_dir()
            info = archive.getinfo(FILE_NAME)
            assert info.compress_type == zipfile.ZIP_STORED
            with archive.open(info) as entry:
                verify_payload(entry)
    print(f"Streamed and verified {PAYLOAD_SIZE:,} ZIP payload bytes in {time.monotonic() - start:.2f}s")


def main():
    compose("run", "--rm", "-T", "binbin", "user", "add", "owner", "--password-stdin",
            input=(PASSWORD + "\n").encode())
    compose("up", "--detach", "--no-build")
    ready()
    with call("/healthz", public=True) as response:
        assert response.status == 204
    with call("/api/login", method="POST", data={"username": "owner", "password": PASSWORD}) as response:
        cookie = response.headers["Set-Cookie"]
        assert "HttpOnly" in cookie and "SameSite=Lax" in cookie
    with call("/api/shares/pastes", method="POST", data={
        "title": "Paste smoke", "text": "persistent paste\nline two", "language": "text",
    }) as response:
        paste = json.load(response)

    manifest = json.dumps({"title": "Files smoke", "entries": [
        {"path": FILE_NAME, "kind": "file", "part": "file-0", "size": PAYLOAD_SIZE},
        {"path": "handoff/empty", "kind": "directory"},
    ]}).encode()
    prefix = (b'--smoke\r\nContent-Disposition: form-data; name="manifest"\r\n\r\n' + manifest
              + b'\r\n--smoke\r\nContent-Disposition: form-data; name="file-0"; filename="file"\r\n\r\n')
    suffix = b"\r\n--smoke--\r\n"

    def multipart():
        yield prefix
        yield from payload()
        yield suffix

    key = f"{time.time_ns() // 1_000_000}-{uuid.uuid4()}"
    with call("/api/shares/files", method="POST", data=multipart(), headers={
        "Content-Type": "multipart/form-data; boundary=smoke",
        "Content-Length": str(len(prefix) + PAYLOAD_SIZE + len(suffix)),
        "Idempotency-Key": key,
    }) as response:
        assert response.status == 201
        files = json.load(response)
    with call("/api/uploads/" + key) as response:
        assert json.load(response)["share"] == files

    with call("/") as response:
        shell = response.read()
        assert b'data-palette="cobalt"' in shell
    with call("/login", public=True) as response:
        assert response.read() == shell
    with call("/s/unknown", public=True) as response:
        assert response.read() == shell
    for share, description in ((paste, "Paste · 2 lines"), (files, "1 file · ")):
        with call(share_path(share), public=True) as response:
            assert response.headers["Referrer-Policy"] == "no-referrer"
            assert response.headers["Cache-Control"] == "no-store"
            html = response.read()
            assert b'<div id="root"></div>' in html
            assert f'<meta property="og:title" content="{share["title"]}"'.encode() in html
            assert f'<meta property="og:description" content="{description}'.encode() in html
    css = re.search(rb'href="(/assets/[^"]+\.css)"', shell)[1].decode()
    with call(css, public=True) as response:
        assert b"#192c55" in response.read()

    verify_public(paste, files)
    compose("restart", "binbin")
    ready()
    with call("/api/shares") as response:
        assert json.load(response)["total"] == 2
    verify_public(paste, files)
    compose("exec", "-T", "binbin", "binbin", "user", "list")
    compose("exec", "-T", "binbin", "binbin", "user", "delete", "owner", "--yes")
    for path, status in (
        (metadata_path(paste), 404), (metadata_path(files) + "/archive.zip", 404), ("/api/session", 401)
    ):
        try:
            call(path).close()
            raise AssertionError(f"Expected HTTP {status} after account deletion")
        except urllib.error.HTTPError as error:
            assert error.code == status, error.code
    print("Compose smoke passed")


if __name__ == "__main__":
    main()
