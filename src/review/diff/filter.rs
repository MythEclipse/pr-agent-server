const AUTO_GENERATED_EXACT: [&str; 15] = [
    "package-lock.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "composer.lock",
    "gemfile.lock",
    "poetry.lock",
    "go.sum",
    ".terraform.lock.hcl",
    "uv.lock",
    "cargo.lock",
    "pipfile.lock",
    "mix.lock",
    "pubspec.lock",
    "bun.lock",
    "bun.lockb",
];

const AUTO_GENERATED_SUFFIXES: [&str; 5] = [".min.js", ".min.css", ".js.map", ".ts.map", ".css.map"];

const BAD_EXTENSIONS: [&str; 27] = [
    "jpg", "jpeg", "png", "gif", "bmp", "webp", "ico", "svg", "tiff", "woff", "woff2", "ttf", "otf", "eot", "zip",
    "gz", "tar", "7z", "rar", "pdf", "wasm", "mp3", "mp4", "mov", "avi", "mkv", "exe",
];

const BAD_EXTENSIONS_MORE: [&str; 3] = ["dll", "so", "bin"];

pub fn is_generated_or_invalid_file(filename: &str) -> bool {
    if filename.is_empty() {
        return false;
    }
    let normalized = filename.replace('\\', "/");
    let base = normalized.split('/').next_back().unwrap_or("").to_lowercase();
    if AUTO_GENERATED_EXACT.contains(&base.as_str()) {
        return true;
    }
    let lower = filename.to_lowercase();
    if AUTO_GENERATED_SUFFIXES.iter().any(|s| lower.ends_with(s)) {
        return true;
    }
    let Some(dot) = base.rfind('.') else {
        return false;
    };
    if dot == 0 {
        return false;
    }
    let ext = &base[dot + 1..];
    BAD_EXTENSIONS.contains(&ext) || BAD_EXTENSIONS_MORE.contains(&ext)
}

pub fn should_skip_patch(filename: &str, skip_types: &[String]) -> bool {
    let default = [".md".to_string(), ".txt".to_string()];
    let skip = if skip_types.is_empty() {
        &default[..]
    } else {
        skip_types
    };
    skip.iter().any(|t| filename.ends_with(t.as_str()))
}
