# Binbin

Binbin is a self-hosted workspace for sharing files, folders, and pasted text. Account holders create and manage shares. Anyone with a link can read a paste or download the original files individually or as a ZIP. Add `/raw` to a paste link to get its plain text, for example with `curl`.

## Start with Docker Compose

Install Docker with the Compose plugin and run these commands from this directory.

```sh
docker compose build
docker compose run --rm binbin user add alice
docker compose up -d
```

Open `http://localhost:8080` and sign in as `alice`. The workspace and public links use the same origin. To run a published version, set `BINBIN_IMAGE` in a Compose `.env` file to `ghcr.io/<owner>/<image>:v1.0.0`, run `docker compose pull`, then use `docker compose up -d --no-build`.

### Configure the instance

| Setting | Default | Description |
| --- | --- | --- |
| `BINBIN_PUBLIC_URL` | `http://localhost:8080` | Browser-visible HTTP or HTTPS origin. It determines generated links, the allowed origin for write requests, and whether the session cookie requires HTTPS. |
| `BINBIN_HOST_ADDRESS` | `127.0.0.1` | Compose host interface. Keep this on loopback for a reverse proxy running on the host. |
| `BINBIN_HOST_PORT` | `8080` | Compose host port. Use the same port in the public URL when accessing Binbin directly. |
| `BINBIN_BIND` | `0.0.0.0:8080` | Binary listen address. Compose forwards to port 8080 inside the container. |
| `BINBIN_DATA_DIR` | `/data` | Data directory used by the server and CLI. Keep this at `/data` with the supplied Compose file. |
| `BINBIN_STATIC_DIR` | `/app/frontend` | Built frontend directory. The supplied image sets up this path. |
| `BINBIN_MAX_FILE_BYTES` | `1073741824` (1 GiB) | Total file bytes per share. Maximum `4000000000` bytes. |
| `BINBIN_MAX_ENTRIES` | `1000` | Files and folders per share, including inferred parent folders. Maximum `10000`. |
| `BINBIN_MAX_PASTE_BYTES` | `1048576` (1 MiB) | UTF-8 bytes per paste. Maximum `16777216`. |
| `BINBIN_LOG_FORMAT` | `json` | Structured log output format (`json`, `pretty`, or `compact`). Use `RUST_LOG` to adjust verbosity. |

Binbin allows four simultaneous uploads, up to 30 minutes per transfer, with a 60-second body idle timeout and an 8 KiB limit on each multipart header block. It checks free space before staging files and keeps a 64 MiB free-space margin. An interrupted file draft can be retried with the same key for 24 hours. Successful status checks recover a link if the upload committed before its response was lost. When the result is uncertain, Edit draft releases the current selection for editing or shows the original link if publication already succeeded.

File previews and downloads stream from disk. Click a filename to open it in a new tab if the browser can display it, or use the download button to save the original file. ZIP downloads store files without compression. The maximum file, entry, and path sizes keep archives within classic ZIP limits. Folder pickers preserve the paths provided by the browser. Drag and drop also preserves empty directories when the browser exposes them. For portable ZIP extraction, new uploads reject paths that collide after case-insensitive comparison and Unicode normalization.

If paste creation is interrupted, resubmit the same draft within 24 hours to recover its link if the server already saved it.

Link previews in chat apps show the share's name and a short summary, such as the file count and size. Expired and unknown links show a generic preview.

Choose when a link expires before creating it: after 1 hour, 1 day, 7 days, 30 days, or never. An expired link stops working immediately, and Binbin's cleanup worker deletes the share and its files shortly afterward.

Active shares shows how many times each link was opened and when it was last opened. Opening the public page or a paste's raw text counts. Your own visits while signed in do not. Sort the list by creation date, name, expiry, or opens. Use the actions menu to edit a share's name or expiry. Its existing link continues to work.

### Configure HTTPS

Put a TLS reverse proxy in front of Binbin for access beyond the local machine. Set `BINBIN_PUBLIC_URL` to the final HTTPS origin and preserve the browser's `Origin` header. Forward the entire site to Binbin, including the frontend and `/api`. Allow enough request space for the configured file limit plus the JSON manifest and multipart framing. Allow up to 30 minutes for an upload and its commit. Disable request buffering so Binbin receives file data as it arrives, and disable response buffering for streamed downloads. Omit recipient paths and tokens from access logs at each proxy or load balancer.

This Nginx location block uses the default limits. Place it inside the TLS server block.

```nginx
location / {
    proxy_pass http://127.0.0.1:8080;
    proxy_http_version 1.1;
    proxy_set_header Host $host;
    client_max_body_size 1100m;
    client_body_timeout 60s;
    proxy_send_timeout 1800s;
    proxy_read_timeout 3600s;
    proxy_request_buffering off;
    proxy_buffering off;
    access_log off;
}
```

### Manage accounts

Use the same image and data volume for every command. With a running instance:

```sh
docker compose exec binbin binbin user add alice
docker compose exec binbin binbin user list
docker compose exec binbin binbin user passwd alice
docker compose exec binbin binbin user delete alice
```

Names are case insensitive and may contain ASCII letters, digits, dots, underscores, and hyphens. `add` and `passwd` use a hidden password prompt. To automate either command, pass `--password-stdin` and supply one line of input. Password changes revoke the account's existing sessions. Sessions expire after seven days.

`user delete` reports the number of active shares and asks for confirmation. Use `--yes` for unattended operations. Deletion immediately revokes the user's sessions and share links. Downloads already underway can finish, and Binbin's cleanup worker reclaims the stored files afterward.

### Back up and upgrade

The Compose named volume holds the SQLite database and its WAL files, staged uploads, and published files. Use a host-local volume and run one Binbin server per volume. Account commands can run against that volume while the server is running. For a bind mount, give UID and GID `10001:10001` read and write access to the data directory and restrict it from other local users.

Stop the server and suspend CLI writes before taking a filesystem backup of the entire data directory. Restore the complete backup to an empty volume, with the same permissions, before starting Binbin. For an upgrade, take a backup, update the image tag, pull, and recreate the container with the existing volume. Binbin applies SQLite migrations and reconciles interrupted uploads before listening. Use `GET /healthz` for liveness and `GET /readyz` for readiness. To roll back across a schema change, restore the backup taken before the upgrade.

## Develop locally

Use the Rust version in `rust-toolchain.toml` and Node version in `.node-version`. Python 3 and `unzip` are used by the integration checks.

In one terminal at the repository root:

```sh
export BINBIN_DATA_DIR="$PWD/data"
export BINBIN_PUBLIC_URL=http://localhost:5173
export BINBIN_BIND=127.0.0.1:8080
cargo run --locked --manifest-path backend/Cargo.toml -- user add alice
cargo run --locked --manifest-path backend/Cargo.toml -- serve
```

In another terminal:

```sh
cd frontend
npm ci
npm run dev -- --strictPort
```

Open `http://localhost:5173`. Vite proxies `/api` to `http://127.0.0.1:8080`. Set `BINBIN_API_TARGET` before starting Vite to use a different backend address. To serve the built app directly, run `npm run build` in `frontend/`, then set `BINBIN_STATIC_DIR` to the absolute path of `frontend/dist` and `BINBIN_PUBLIC_URL` to the server's browser-facing origin.

### Run the checks

```sh
(cd backend && cargo fmt --check && cargo clippy --locked --all-targets -- -D warnings && cargo test --locked)
(cd frontend && npm ci && npm run lint && npm run typecheck && npm test && npm run build)
(cd frontend && npx playwright install chromium && npm run test:e2e)

docker buildx build --platform linux/arm64 --load -t binbin:smoke-arm64 .
./scripts/smoke.sh binbin:smoke-arm64 arm64
docker buildx build --platform linux/amd64 --load -t binbin:smoke-amd64 .
./scripts/smoke.sh binbin:smoke-amd64 amd64
```

The smoke tests provision a new Compose volume, exercise CLI and HTTP operations, restart the service, and verify that the same links and bytes survive. They remove their temporary Compose volumes at exit. Use `BINBIN_SMOKE_FILE_BYTES` to increase the streamed sample size.

### Release to GHCR

The release workflow runs on version tags such as `v1.0.0`. It runs the Rust, frontend, and Playwright checks, builds and smoke-tests Linux amd64 and arm64 images, publishes the multi-platform image to GHCR (also updating `:latest` for the newest stable version tag), and creates a GitHub Release listing all commits since the previous version tag.

By default, the image namespace follows the GitHub repository name. Set the repository Actions variable `BINBIN_IMAGE_NAMESPACE` to `owner/image` if you use a different package name. Give the repository access to publish that GHCR package. Registry write permission is granted only to the tag's publish job.
