//! API: выбор папки на диске.

use super::*;

pub(super) fn api_fs(req: &Req) -> Result<Value, (u16, String)> {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/".to_string());
    let want = req.query.get("path").filter(|p| !p.is_empty()).cloned().unwrap_or_else(|| home.clone());
    let p = std::fs::canonicalize(&want).map_err(|e| (404, format!("{want}: {e}")))?;
    if !p.is_dir() {
        return Err((400, format!("{} is not a folder", p.display())));
    }
    let hidden = req.query.get("hidden").map_or(false, |v| v == "1");
    let mut dirs: Vec<(String, String)> = vec![];
    for e in std::fs::read_dir(&p).map_err(|e| (403, format!("{}: {e}", p.display())))?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if (!hidden && name.starts_with('.')) || !e.path().is_dir() {
            continue;
        }
        dirs.push((name, e.path().to_string_lossy().into_owned()));
    }
    dirs.sort_by_key(|(n, _)| n.to_lowercase());
    let writable = std::fs::metadata(&p).map(|m| !m.permissions().readonly()).unwrap_or(false);
    Ok(json!({
        "ok": true, "path": p.to_string_lossy(), "home": home, "writable": writable,
        "parent": p.parent().map(|x| x.to_string_lossy().into_owned()),
        "dirs": dirs.iter().map(|(n, d)| json!({"name": n, "path": d})).collect::<Vec<_>>(),
    }))
}

pub(super) fn api_fs_mkdir(req: &Req) -> Result<Value, (u16, String)> {
    let b = body_json(req)?;
    let (parent, name) = (b["path"].as_str().unwrap_or(""), b["name"].as_str().unwrap_or("").trim());
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0') {
        return Err((400, "folder name: no slashes, not empty".to_string()));
    }
    let dir = std::path::Path::new(parent).join(name);
    if !std::path::Path::new(parent).is_dir() {
        return Err((400, format!("{parent} is not a folder")));
    }
    std::fs::create_dir(&dir).map_err(|e| (400, format!("{}: {e}", dir.display())))?;
    Ok(json!({"ok": true, "path": dir.to_string_lossy()}))
}

