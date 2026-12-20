use minijinja::{AutoEscape, Environment, UndefinedBehavior, Value};

/// Render a Jinja/Nunjucks prompt template with strict undefined variables,
/// matching the legacy `renderTemplate` (nunjucks with throwOnUndefined).
pub fn render_template(template: &str, data: &serde_json::Value) -> Result<String, String> {
    let mut env = Environment::new();
    env.set_undefined_behavior(UndefinedBehavior::Strict);
    env.set_auto_escape_callback(|_| AutoEscape::None);
    env.add_template("prompt", template)
        .map_err(|e| format!("Template render failed (undefined variable?): {e}"))?;
    let tmpl = env
        .get_template("prompt")
        .map_err(|e| format!("Template render failed (undefined variable?): {e}"))?;
    let context = Value::from_serialize(data);
    tmpl.render(context)
        .map_err(|e| format!("Template render failed (undefined variable?): {e}"))
}
