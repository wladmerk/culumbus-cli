//! API: дерево Drive и состояние папок.

use super::*;

pub(crate) struct TNode {
    pub(super) name: String,
    pub(super) path: String,
    pub(super) folder: bool,
    /// Для папки: размер и число файлов внутри (рекурсивно).
    pub(super) size: i64,
    pub(super) files: i64,
}

pub(crate) struct TreeData {
    pub(super) stamp: String,
    pub(super) nodes: Vec<TNode>,
    /// Путь родителя ("" для верхнего уровня) -> номера детей по имени.
    pub(super) kids: HashMap<String, Vec<usize>>,
    pub(super) index: HashMap<String, usize>,
}

/// Дерево из кеша листинга (без сети). Кеш пересобирается только при изменении кеша или формата документов.
pub(super) fn load_tree(ctx: &Ctx, conn: &rusqlite::Connection, acc: i64) -> Result<Arc<TreeData>, (u16, String)> {
    let _ = cache::ensure(conn);
    let c: (i64, i64, i64) = conn
        .query_row("SELECT count(*), coalesce(max(modified_ms),0), coalesce(sum(version),0) FROM drive_cache WHERE account_id=?1", [acc], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap_or((0, 0, 0));
    let mode = config::get(conn, "docs-format").map_err(|e| (500, e))?;
    let stamp = format!("{c:?}|{mode}");
    if let Some(t) = ctx.tree.lock().unwrap_or_else(|e| e.into_inner()).get(&acc) {
        if t.stamp == stamp {
            return Ok(t.clone());
        }
    }
    let root = config::get_raw(conn, &format!("drive_root.{acc}"))
        .map_err(|e| (500, e))?
        .or_else(|| if config::default_account(conn).ok() == Some(acc) { config::get_raw(conn, "drive_root").ok().flatten() } else { None })
        .ok_or_else(|| {
            let _ = queue_sync(ctx, None, false); // список Drive ещё не загружен: запустить загрузку
            (503, "the Drive list is loading, this can take a minute on the first run".to_string())
        })?;
    let items = cache::load(conn, acc).map_err(|e| (500, e))?;
    let tr = tree::build(&items, &root, &mode);
    let mut nodes: Vec<TNode> = tr
        .list
        .iter()
        .map(|(it, p)| TNode {
            name: p.rsplit('/').next().unwrap_or(p).to_string(),
            path: p.clone(),
            folder: it.is_folder(),
            size: if it.is_folder() { 0 } else { it.size.unwrap_or(0) },
            files: if it.is_folder() { 0 } else { 1 },
        })
        .collect();
    let index: HashMap<String, usize> = nodes.iter().enumerate().map(|(i, n)| (n.path.clone(), i)).collect();
    let adds: Vec<(usize, i64, i64)> = nodes.iter().enumerate().filter(|(_, n)| !n.folder).map(|(i, n)| (i, n.size, n.files)).collect();
    for (i, sz, fc) in adds {
        let mut cur = nodes[i].path.clone();
        while let Some((parent, _)) = cur.rsplit_once('/') {
            if let Some(&j) = index.get(parent) {
                nodes[j].size += sz;
                nodes[j].files += fc;
            }
            cur = parent.to_string();
        }
    }
    let mut kids: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, n) in nodes.iter().enumerate() {
        kids.entry(n.path.rsplit_once('/').map_or(String::new(), |(p, _)| p.to_string())).or_default().push(i);
    }
    for v in kids.values_mut() {
        v.sort_by_key(|&i| nodes[i].name.to_lowercase());
    }
    let t = Arc::new(TreeData { stamp, nodes, kids, index });
    ctx.tree.lock().unwrap_or_else(|e| e.into_inner()).insert(acc, t.clone());
    Ok(t)
}

pub(super) struct LinkInfo {
    root: String,
    local: String,
    /// Исключения как полные пути Drive.
    excl: Vec<String>,
}

pub(super) fn link_infos(conn: &rusqlite::Connection, acc: i64) -> Result<Vec<LinkInfo>, (u16, String)> {
    let mut out = vec![];
    for l in config::links(conn).map_err(|e| (500, e))?.into_iter().filter(|l| l.account_id == acc) {
        let excl = config::exclusions(conn, l.id).map_err(|e| (500, e))?.into_iter().map(|r| format!("{}/{r}", l.drive_path)).collect();
        out.push(LinkInfo { root: l.drive_path, local: l.local_dir, excl });
    }
    Ok(out)
}

/// Связь «отмеченные файлы папки»: папка Drive, её локальная папка и отмеченные файлы (полные пути Drive).
pub(super) struct PickInfo {
    root: String,
    local: String,
    picked: Vec<String>,
}

pub(super) fn pick_infos(conn: &rusqlite::Connection, acc: i64) -> Result<Vec<PickInfo>, (u16, String)> {
    let mut out = vec![];
    for l in config::pick_links(conn).map_err(|e| (500, e))?.into_iter().filter(|l| l.account_id == acc) {
        let picked = config::picks(conn, l.id).map_err(|e| (500, e))?.into_iter().map(|r| format!("{}/{r}", l.drive_path)).collect();
        out.push(PickInfo { root: l.drive_path, local: l.local_dir, picked });
    }
    Ok(out)
}

pub(super) fn under(p: &str, dir: &str) -> bool {
    p.len() > dir.len() && p.starts_with(dir) && p.as_bytes()[dir.len()] == b'/'
}

/// Состояние папки относительно связей: synced | partial | excluded | none, плюс подробности для интерфейса.
pub(super) fn node_state(path: &str, folder: bool, links: &[LinkInfo], picks: &[PickInfo]) -> Value {
    if let Some(l) = links.iter().find(|l| l.root == path || under(path, &l.root)) {
        let local = format!("{}{}", l.local, &path[l.root.len()..]);
        if config::is_excluded(path, &l.excl) {
            return json!({"state": "excluded", "link": l.root, "local": local, "exclusion_root": l.excl.iter().any(|e| e == path)});
        }
        let n = l.excl.iter().filter(|e| under(e, path)).count();
        return json!({"state": if n > 0 { "partial" } else { "synced" }, "link": l.root, "link_root": l.root == path, "local": local, "excluded_count": n});
    }
    // папка с отмеченными файлами: сама папка не подключается целиком, галочка у неё недоступна
    let pk = picks.iter().find(|p| p.root == path);
    if links.iter().any(|l| under(&l.root, path)) || pk.is_some() {
        let mut v = json!({"state": "partial", "contains_links": true});
        if let Some(pk) = pk {
            v["picked"] = json!(pk.picked.len());
            v["local"] = json!(pk.local);
        }
        return v;
    }
    // файл в папке с отмеченными файлами
    if !folder {
        if let Some(pk) = path.rsplit_once('/').and_then(|(par, _)| picks.iter().find(|p| p.root == par)) {
            let name = path.rsplit('/').next().unwrap_or(path);
            if pk.picked.iter().any(|f| f == path) {
                return json!({"state": "synced", "link": pk.root, "pick": true, "local": format!("{}/{name}", pk.local)});
            }
        }
    }
    json!({"state": "none"})
}

pub(super) fn api_tree(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let conn = db(ctx)?;
    let acc = acc_query(&conn, req)?;
    let t = load_tree(ctx, &conn, acc)?;
    let path = req.query.get("path").map(|p| p.trim_matches('/').to_string()).unwrap_or_default();
    if !path.is_empty() && !t.index.get(&path).map_or(false, |&i| t.nodes[i].folder) {
        return Err((404, format!("no folder `{path}` on Drive")));
    }
    let links = link_infos(&conn, acc)?;
    let picks = pick_infos(&conn, acc)?;
    let files = req.query.get("files").map_or(false, |v| v == "1");
    let rows: Vec<Value> = t
        .kids
        .get(&path)
        .map(|v| v.as_slice())
        .unwrap_or(&[])
        .iter()
        .map(|&i| &t.nodes[i])
        .filter(|n| n.folder || files)
        .map(|n| {
            let mut v = node_state(&n.path, n.folder, &links, &picks);
            let has_children = t.kids.get(&n.path).map_or(false, |k| k.iter().any(|&j| t.nodes[j].folder));
            let has_files = t.kids.get(&n.path).map_or(false, |k| k.iter().any(|&j| !t.nodes[j].folder));
            v["name"] = json!(n.name);
            v["path"] = json!(n.path);
            v["folder"] = json!(n.folder);
            v["size"] = json!(n.size);
            v["files"] = json!(n.files);
            v["has_children"] = json!(has_children);
            v["has_files"] = json!(has_files);
            v
        })
        .collect();
    let free = links.first().and_then(|l| disk_free(&l.local)).or_else(|| config::root_for(&conn, acc).ok().and_then(|r| disk_free(&r)));
    let mut out = json!({"ok": true, "path": path, "children": rows, "disk_free": free, "root": config::root_for(&conn, acc).unwrap_or_default()});
    // the first Drive listing is still pending or running: an empty tree then means "not loaded yet", not "no folders"
    let listed = cache::listing_progress(acc);
    out["loading"] = json!(listed.is_some() || cache::never_listed(&conn, acc));
    if let Some(n) = listed {
        out["listed"] = json!(n);
    }
    if path.is_empty() {
        // файлы прямо в корне Drive синхронизируются отдельной галочкой
        let (count, size) = t.nodes.iter().filter(|n| !n.folder && !n.path.contains('/')).fold((0i64, 0i64), |a, n| (a.0 + 1, a.1 + n.size));
        let link = config::root_files_link(&conn, acc).map_err(|e| (500, e))?;
        let excluded = link.as_ref().map(|l| config::exclusions(&conn, l.id).unwrap_or_default()).unwrap_or_default();
        let mut files: Vec<Value> = t
            .nodes
            .iter()
            .filter(|n| !n.folder && !n.path.contains('/'))
            .map(|n| json!({"name": n.name, "path": n.path, "size": n.size, "excluded": config::is_excluded(&n.path, &excluded)}))
            .collect();
        files.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        out["root_files"] = json!({"enabled": link.is_some(), "local_dir": link.map(|l| l.local_dir), "count": count, "size": size, "files": files});
    }
    Ok(out)
}

pub(super) fn api_root_files(ctx: &Ctx, req: &Req) -> Result<Value, (u16, String)> {
    let b = body_json(req)?;
    let on = b["enabled"].as_bool().ok_or((400, "enabled: true or false".to_string()))?;
    let conn = db(ctx)?;
    let acc = acc_arg(&conn, b.get("account"))?;
    config::set_root_files(&conn, acc, on).map_err(|e| (400, e))?;
    let queued = if on { queue_sync(ctx, None, false)? } else { false };
    Ok(json!({"ok": true, "enabled": on, "queued": queued}))
}

