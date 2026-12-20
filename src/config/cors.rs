use laravel::config;
use laravel::config::Env;
use laravel::config::cors::{Allowed, Cors};
use laravel::time::ToSpan;

#[config::section]
fn cors(env: &Env) -> Cors {
    let origin = env
        .get::<String>("WEB_ORIGIN")
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "http://localhost:5173".to_owned());
    Cors {
        paths: vec!["api/*".to_owned(), "*".to_owned()],
        methods: Allowed::Any,
        origins: Allowed::only([origin]),
        origin_patterns: Vec::new(),
        headers: Allowed::Any,
        exposed_headers: Vec::new(),
        max_age: Some(0.seconds().into()),
        credentials: true,
    }
}
