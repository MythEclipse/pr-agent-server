// Generated/invalid file detection and patch-skip rules.

import type { Config } from "../../infrastructure/config/legacy-config.ts"

const AUTO_GENERATED_EXACT = new Set([
	"package-lock.json",
	"yarn.lock",
	"pnpm-lock.yaml",
	"composer.lock",
	"Gemfile.lock",
	"poetry.lock",
	"go.sum",
	".terraform.lock.hcl",
	"uv.lock",
	"Cargo.lock",
	"Pipfile.lock",
	"mix.lock",
	"pubspec.lock",
	"bun.lock",
	"bun.lockb",
])
const AUTO_GENERATED_SUFFIXES = [".min.js", ".min.css", ".js.map", ".ts.map", ".css.map"]

// Bad extensions: subset of pr_agent's large map. Kept small but functional;
// configurable via env if needed.
const BAD_EXTENSIONS = new Set([
	"jpg",
	"jpeg",
	"png",
	"gif",
	"bmp",
	"webp",
	"ico",
	"svg",
	"tiff",
	"woff",
	"woff2",
	"ttf",
	"otf",
	"eot",
	"zip",
	"gz",
	"tar",
	"7z",
	"rar",
	"pdf",
	"wasm",
	"mp3",
	"mp4",
	"mov",
	"avi",
	"mkv",
	"exe",
	"dll",
	"so",
	"bin",
])

export function isGeneratedOrInvalidFile(filename: string): boolean {
	if (!filename) return false
	const base = (filename.replace(/\\/g, "/").split("/").pop() ?? "").toLowerCase()
	if (AUTO_GENERATED_EXACT.has(base)) return true
	const lower = filename.toLowerCase()
	if (AUTO_GENERATED_SUFFIXES.some((s) => lower.endsWith(s))) return true
	const dot = base.lastIndexOf(".")
	if (dot <= 0) return false
	const ext = base.slice(dot + 1)
	return BAD_EXTENSIONS.has(ext)
}

export function shouldSkipPatch(filename: string, cfg?: Config): boolean {
	const skip = cfg?.patchExtensionSkipTypes ?? [".md", ".txt"]
	return skip.some((t) => filename.endsWith(t))
}
