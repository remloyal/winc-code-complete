use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::host::documents::DocumentState;

const MAX_IMPORT_FILES: usize = 8;

// ---------------------------------------------------------------------------
// Import resolution
// ---------------------------------------------------------------------------

pub(super) fn is_import_like(trimmed: &str) -> bool {
    trimmed.starts_with("import ")
        || trimmed.starts_with("import{")
        || trimmed.starts_with("import(")
        || trimmed.starts_with("from ")
        || trimmed.starts_with("use ")
        || trimmed.starts_with("pub use ")
        || trimmed.starts_with("pub(crate) use ")
        || trimmed.starts_with("extern crate ")
        || trimmed.starts_with("#include ")
        || trimmed.starts_with("using ")
        || trimmed.starts_with("require(")
        || (trimmed.starts_with("const ") && trimmed.contains("require("))
        || (trimmed.starts_with("export ") && trimmed.contains(" from "))
        || (trimmed.starts_with("mod ") && trimmed.ends_with(';'))
}

pub(super) fn resolve_import_paths(
    doc: &DocumentState,
    workspace_root: Option<&Path>,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Some(doc_path) = doc.path.as_ref() else {
        return out;
    };
    let Some(doc_dir) = doc_path.parent() else {
        return out;
    };
    let root = workspace_root.unwrap_or(doc_dir);
    let root_canon = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let scan_lines = doc.rope.len_lines().min(120);

    for idx in 0..scan_lines {
        let raw = doc.rope.line(idx).to_string();
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        // Rust `mod foo;` and `use` statements.
        if let Some(rest) = line.strip_prefix("mod ").and_then(|r| r.strip_suffix(';')) {
            let name = rest.trim();
            if is_simple_module(name) {
                push_candidates(&mut out, &mut seen, doc_dir.join(name), &root_canon);
            }
            continue;
        }
        if line.starts_with("use ")
            || line.starts_with("pub use ")
            || line.starts_with("pub(crate) use ")
        {
            if let Some((module, _)) = parse_rust_use(line) {
                let base = if let Some(rest) = module.strip_prefix("super::") {
                    doc_dir.join(rest.replace("::", "/"))
                } else if let Some(rest) = module.strip_prefix("self::") {
                    doc_dir.join(rest.replace("::", "/"))
                } else if let Some(rest) = module.strip_prefix("crate::") {
                    root.join(rest.replace("::", "/"))
                } else {
                    root.join(module.replace("::", "/"))
                };
                push_candidates(&mut out, &mut seen, base.clone(), &root_canon);
                // Also try crate `src/` layout and doc-relative layout.
                if let Some(rest) = module.strip_prefix("crate::") {
                    push_candidates(
                        &mut out,
                        &mut seen,
                        root.join("src").join(rest.replace("::", "/")),
                        &root_canon,
                    );
                }
                push_candidates(
                    &mut out,
                    &mut seen,
                    doc_dir.join(module.replace("::", "/")),
                    &root_canon,
                );
                if out.len() >= MAX_IMPORT_FILES {
                    return out;
                }
            }
            continue;
        }
        // Python imports.
        if line.starts_with("from ") || line.starts_with("import ") {
            for (module, level) in parse_python_import(line) {
                let mut base = if level > 0 {
                    let mut dir = doc_dir.to_path_buf();
                    for _ in 1..level {
                        dir = dir.parent().map(Path::to_path_buf).unwrap_or(dir);
                    }
                    dir.join(module.replace('.', "/"))
                } else {
                    root.join(module.replace('.', "/"))
                };
                push_candidates(&mut out, &mut seen, base.clone(), &root_canon);
                if level == 0 {
                    base = doc_dir.join(module.replace('.', "/"));
                    push_candidates(&mut out, &mut seen, base, &root_canon);
                }
                if out.len() >= MAX_IMPORT_FILES {
                    return out;
                }
            }
            continue;
        }
        // JS/TS/C/C++ quoted module paths.
        for quoted in extract_quoted_paths(line) {
            if quoted.starts_with('.') || line.starts_with("#include") {
                let base = doc_dir.join(&quoted);
                push_candidates(&mut out, &mut seen, base, &root_canon);
                if out.len() >= MAX_IMPORT_FILES {
                    return out;
                }
            }
        }
    }
    out
}

fn is_simple_module(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn parse_rust_use(line: &str) -> Option<(String, String)> {
    let rest = line
        .strip_prefix("pub(crate) use ")
        .or_else(|| line.strip_prefix("pub use "))
        .or_else(|| line.strip_prefix("use "))?;
    let rest = rest.split(';').next()?.trim();
    let module = rest
        .split('{')
        .next()
        .unwrap_or(rest)
        .trim_end_matches(':')
        .trim();
    if module.is_empty() {
        return None;
    }
    let first = module.split("::").next().unwrap_or("");
    if !matches!(first, "crate" | "self" | "super") && module.split("::").count() < 2 {
        // A plain `use foo;` is usually a crate; still try local module files.
    }
    Some((module.to_owned(), String::new()))
}

fn parse_python_import(line: &str) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    if let Some(rest) = line.strip_prefix("from ") {
        let Some((module, _)) = rest.split_once(" import ") else {
            return out;
        };
        let module = module.trim();
        let level = module.chars().take_while(|c| *c == '.').count();
        let name = module.trim_start_matches('.').trim();
        if !name.is_empty() {
            out.push((name.to_owned(), level));
        }
    } else if let Some(rest) = line.strip_prefix("import ") {
        for item in rest.split(',') {
            let module = item.split_whitespace().next().unwrap_or("");
            if !module.is_empty() {
                out.push((module.to_owned(), 0));
            }
        }
    }
    out
}

fn extract_quoted_paths(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    for quote in ['\'', '"'] {
        let mut rest = line;
        while let Some(start) = rest.find(quote) {
            let after = &rest[start + 1..];
            let Some(end) = after.find(quote) else {
                break;
            };
            let value = &after[..end];
            if !value.is_empty() {
                out.push(value.to_owned());
            }
            rest = &after[end + 1..];
        }
    }
    out
}

fn push_candidates(
    out: &mut Vec<PathBuf>,
    seen: &mut HashSet<PathBuf>,
    base: PathBuf,
    root_canon: &Path,
) {
    let mut candidates = vec![base.clone()];
    if base.extension().is_none() {
        for ext in [
            "rs", "py", "ts", "tsx", "js", "jsx", "go", "c", "h", "cpp", "hpp", "java", "rb",
        ] {
            candidates.push(base.with_extension(ext));
        }
        candidates.push(base.join("mod.rs"));
        candidates.push(base.join("index.ts"));
        candidates.push(base.join("index.tsx"));
        candidates.push(base.join("index.js"));
        candidates.push(base.join("__init__.py"));
    }
    for candidate in candidates {
        if !candidate.is_file() {
            continue;
        }
        let Ok(canon) = candidate.canonicalize() else {
            continue;
        };
        if !canon.starts_with(root_canon) {
            continue;
        }
        if seen.insert(canon.clone()) {
            out.push(candidate);
            if out.len() >= MAX_IMPORT_FILES {
                return;
            }
        }
    }
}

pub(super) fn path_within(path: &Path, root: &Path) -> bool {
    let norm = |p: &Path| {
        let s = p.to_string_lossy().replace('\\', "/");
        let s = s.strip_prefix("//?/").unwrap_or(&s).to_owned();
        if cfg!(windows) {
            s.to_ascii_lowercase()
        } else {
            s
        }
    };
    norm(path).starts_with(&norm(root))
}
