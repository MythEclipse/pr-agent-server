use laravel::prelude::*;
use laravel::view::Html;
use serde_json::{Value, json};

/// `GET /api/docs/spec` — the HTTP API surface.
pub async fn spec() -> Json<Value> {
    Json(json!({
        "openapi": "3.0.3",
        "info": { "title": "PR-Agent API", "version": "1.0.0" },
        "paths": {
            "/health": { "get": { "summary": "Liveness probe" }, "post": { "summary": "Liveness probe" } },
            "/up": { "get": { "summary": "Framework liveness probe" } },
            "/api/version": { "get": { "summary": "Framework version" } },
            "/setup/callback": { "get": { "summary": "GitHub App manifest callback" }, "post": { "summary": "GitHub App manifest callback" } },
            "/api/v1/github_webhooks": { "post": { "summary": "GitHub pull_request webhook (HMAC)" } },
            "/": { "get": { "summary": "Dashboard home" }, "post": { "summary": "Legacy webhook alias (HMAC)" } },
            "/api/v1/notify_review": { "post": { "summary": "Worker notification (HMAC)" } },
            "/api/metrics": { "get": { "summary": "Prometheus metrics" } },
            "/api/analytics": { "get": { "summary": "Analytics JSON summary (admin or bearer token)" } },
            "/login": { "get": { "summary": "Login page" }, "post": { "summary": "Password sign-in" } },
            "/logout": { "post": { "summary": "Sign out" } },
            "/auth/{provider}/redirect": { "get": { "summary": "Social sign-in redirect" } },
            "/api/auth/callback/{provider}": { "get": { "summary": "Social sign-in callback" } },
            "/api/v1/me": { "get": { "summary": "Current session (session auth)" } },
            "/reviews": { "get": { "summary": "Reviews dashboard page (admin)" } },
            "/reviews/{id}": { "get": { "summary": "Review detail page (admin)" } },
            "/agent": { "get": { "summary": "Internal agent runs dashboard page (admin)" } },
            "/agent/{id}": { "get": { "summary": "Internal agent run detail trace page (admin)" } },
            "/api/v1/reviews": { "get": { "summary": "List review history (admin)" } },
            "/api/v1/reviews/counts": { "get": { "summary": "Review counts per status (admin)" } },
            "/api/v1/reviews/{id}": { "get": { "summary": "Get one review (admin)" } },
            "/api/v1/queue/stats": { "get": { "summary": "Queue stats (admin)" } },
            "/api/v1/agent/runs": { "get": { "summary": "List internal agent runs (admin)" } },
            "/api/v1/agent/runs/counts": { "get": { "summary": "Internal agent run counts per status (admin)" } },
            "/api/v1/agent/runs/{id}": { "get": { "summary": "Get one internal agent run with step trace (admin)" } },
            "/api/docs": { "get": { "summary": "API documentation page" } },
            "/api/docs/spec": { "get": { "summary": "This document" } },
            "/api/docs/{*path}": { "get": { "summary": "API documentation page fallback" } },
        }
    }))
}

/// `GET /api/docs` — dependency-free docs UI reading the spec.
pub async fn page() -> Html {
    Html::raw(render_docs_page("/api/docs/spec"))
}

pub fn render_docs_page(spec_path: &str) -> String {
    format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<title>PR-Agent API</title>
<style>
  body {{ font: 14px/1.5 ui-monospace, monospace; margin: 2rem auto; max-width: 60rem; padding: 0 1rem; }}
  h1 {{ font-size: 1.2rem; }}
  code {{ background: #f4f4f5; padding: 0.1rem 0.3rem; border-radius: 3px; }}
  li {{ margin: 0.2rem 0; }}
  .m {{ color: #16a34a; font-weight: 600; }}
  .err {{ color: #b91c1c; }}
</style>
</head>
<body>
<h1>PR-Agent API</h1>
<p>OpenAPI document: <a href="{spec_path}">{spec_path}</a></p>
<ul id="ops"><li class="err">loading…</li></ul>
<script type="module">
  const list = document.getElementById("ops")
  try {{
    const spec = await (await fetch("{spec_path}")).json()
    const rows = Object.entries(spec.paths ?? {{}}).flatMap(([path, item]) =>
      Object.keys(item).map((method) => ({{ path, method }})),
    )
    list.innerHTML = rows.length
      ? rows.map(({{ path, method }}) => `<li><span class="m">${{method.toUpperCase()}}</span> <code>${{path}}</code></li>`).join("")
      : `<li class="err">no procedures exposed</li>`
  }} catch (err) {{
    list.innerHTML = `<li class="err">${{String(err)}}</li>`
  }}
</script>
</body>
</html>"#
    )
}
