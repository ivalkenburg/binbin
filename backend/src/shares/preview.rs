//! Serves the app shell for public links with the share's title and summary in
//! its meta tags, so chat apps can show a useful link preview.

use axum::{
    extract::{Path, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};

use crate::{db, web::AppState};

const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];

#[derive(sqlx::FromRow)]
struct Preview {
    title: String,
    kind: String,
    file_count: i64,
    total_bytes: i64,
    line_count: i64,
}

fn format_size(bytes: i64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if (value * 10.0).round() >= 10_240.0 && unit < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    let rounded = format!("{value:.1}");
    format!(
        "{} {}",
        rounded.strip_suffix(".0").unwrap_or(&rounded),
        UNITS[unit - 1]
    )
}

fn plural(count: i64, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

fn summary(share: &Preview) -> String {
    if share.kind == "paste" {
        format!("Paste · {}", plural(share.line_count, "line", "lines"))
    } else {
        format!(
            "{} · {}",
            plural(share.file_count, "file", "files"),
            format_size(share.total_bytes)
        )
    }
}

fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            c => escaped.push(c),
        }
    }
    escaped
}

/// Adds Open Graph tags for a share to the app shell's `<head>`.
fn with_preview(shell: &str, share: &Preview) -> String {
    let title = escape(&share.title);
    let description = escape(&summary(share));
    let tags = format!(
        r#"<meta property="og:site_name" content="Binbin" />
    <meta property="og:type" content="website" />
    <meta property="og:title" content="{title}" />
    <meta property="og:description" content="{description}" />
    <meta name="twitter:card" content="summary" />
  </head>"#
    );
    let shell = shell.replacen(
        "<title>Binbin</title>",
        &format!("<title>{title} · Binbin</title>"),
        1,
    );
    shell.replacen("</head>", &tags, 1)
}

async fn shell(state: &AppState, token: &str) -> std::io::Result<String> {
    let shell = tokio::fs::read_to_string(state.config.static_dir.join("index.html")).await?;
    // Expired and unknown links get the generic shell so no title leaks.
    let share: Option<Preview> = sqlx::query_as(concat!(
        "SELECT title, kind, file_count, total_bytes, line_count FROM shares WHERE token = ? AND ",
        live!()
    ))
    .bind(token)
    .bind(db::now())
    .fetch_optional(&state.db)
    .await
    .unwrap_or_else(|error| {
        tracing::warn!(event = "share.preview_failed", %error, "Could not load link preview");
        None
    });
    Ok(match share {
        Some(share) => with_preview(&shell, &share),
        None => shell,
    })
}

pub async fn page(State(state): State<AppState>, Path(token): Path<String>) -> Response {
    match shell(&state, &token).await {
        Ok(html) => (
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            )],
            html,
        )
            .into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_sizes_like_the_workspace() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(5), "5 B");
        assert_eq!(format_size(1023), "1023 B");
        assert_eq!(format_size(1024), "1 KiB");
        assert_eq!(format_size(1024 * 1024 - 1), "1 MiB");
        assert_eq!(format_size(25 * 1024 * 1024 + 300_000), "25.3 MiB");
        assert_eq!(format_size(1024_i64.pow(3) - 1), "1 GiB");
        assert_eq!(format_size(1024_i64.pow(4)), "1 TiB");
    }

    #[test]
    fn escapes_html_in_titles() {
        assert_eq!(
            escape(r#"<b>"Tom's" & co</b>"#),
            "&lt;b&gt;&quot;Tom&#39;s&quot; &amp; co&lt;/b&gt;"
        );
    }
}
