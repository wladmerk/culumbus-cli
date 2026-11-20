//! cargo run --example sync -- [--apply] [--on-conflict ask|keep_local|keep_cloud|keep_both] [--loop SEC] sync-test ~/GDriveTest 2>/dev/null
//! Без --apply печатает план. С --loop повторяет проход каждые SEC секунд; остановка: touch ~/.config/culumbus/stop
//! (Ctrl+C посреди --apply может оставить базу позади диска: новый файл уйдёт в Drive повторно).
//! Нужна база от `state baseline`. Меняет Drive (выгрузка, корзина Drive) и локальную папку (корзина ОС).
//! Копии проигравшей стороны: ~/.local/share/culumbus/conflicts/conflict-<unix>/{local,cloud}/...
//! ponytail: один процесс на базу (блокировки нет); аккаунт id 1.
use culumbus::{
    apply, auth, cache,
    conflict::{self, Policy, Step},
    db, drive,
    engine::{Action, Kind},
    push, scan, state, tree,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

struct Opts {
    sub: String,
    local_dir: String,
    policy: Policy,
    apply_it: bool,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Положить элемент Drive в `dest` (папка, экспорт Google-документа или обычный файл). false = тип не поддержан.
fn fetch(access: &str, it: &drive::Item, dest: &Path) -> Result<bool, String> {
    if it.is_folder() {
        std::fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    } else if let Some(m) = drive::export_mime(&it.mime, "office") {
        apply::store_over(dest, &it.id, it.modified_ms, None, culumbus::hash::HashKind::Md5, |w| drive::export(access, &it.id, m, w))?;
    } else if it.mime.starts_with("application/vnd.google-apps.") {
        return Ok(false);
    } else {
        apply::store_over(dest, &it.id, it.modified_ms, it.hash.as_deref(), culumbus::hash::HashKind::Md5, |w| drive::download(access, &it.id, w))?;
    }
    Ok(true)
}

/// Время головной ревизии документа. Ревизия не может быть новее файла: если новее (больше допуска), документ
/// успели изменить после листинга, и записывать её нельзя, иначе эта правка осталась бы незамеченной.
/// Старше файла бывает (переименование сдвигает время файла, ревизию не трогает), это нормально.
fn rev_for(access: &str, it: &drive::Item) -> Result<Option<i64>, String> {
    if !it.is_gdoc() {
        return Ok(None);
    }
    Ok(drive::head_revision_ms(access, &it.id)?.filter(|r| *r <= it.modified_ms + db::TIME_TOLERANCE_MS))
}

/// Переименование/перемещение: делает его на другой стороне, обновляет базу и подгоняет пути в памяти,
/// чтобы дальше план видел уже новые пути. `false`: перенести нельзя, решает обычный план (удаление + создание).
/// Без `apply_it` ничего не меняет, только подгоняет пути (для показа плана).
#[allow(clippy::too_many_arguments)]
fn do_move(
    access: &str,
    conn: &rusqlite::Connection,
    m: &state::Move,
    base: &mut HashMap<String, state::Base>,
    cloud: &mut HashMap<String, drive::Item>,
    local: &mut HashMap<String, scan::Local>,
    sub_id: &str,
    local_dir: &str,
    apply_it: bool,
) -> Result<bool, String> {
    let (pp, name) = match m.to.rsplit_once('/') {
        Some((pp, n)) => (pp, n),
        None => ("", m.to.as_str()),
    };
    let parent_node = if pp.is_empty() {
        None
    } else {
        match base.get(pp) {
            Some(b) => Some(b.node),
            None => return Ok(false), // новая папка, ещё не синхронизированная
        }
    };
    match m.side {
        state::MoveSide::Local => {
            let item = cloud.get(&m.from).ok_or("no cloud item")?.clone();
            let Some(cname) = tree::cloud_name(&item, name, "office") else { return Ok(false) };
            let new_parent = if pp.is_empty() {
                sub_id.to_string()
            } else {
                match cloud.get(pp) {
                    Some(p) => p.id.clone(),
                    None => return Ok(false),
                }
            };
            let old_parent = item.parent.clone().unwrap_or_default();
            // документ в облаке до переименования совпадал с базой: после него записываем новое время и ревизию,
            // иначе сдвиг modifiedTime от самого переименования выглядел бы как чужая правка
            let synced = item.is_gdoc()
                && base.get(&m.from).map_or(false, |b| (b.cl.modified_ms - item.modified_ms).abs() < db::TIME_TOLERANCE_MS);
            let base_mod = base.get(&m.from).map_or(0, |b| b.cl.modified_ms);
            let mut sig = None;
            let moved = if apply_it {
                let changed = !old_parent.is_empty() && new_parent != old_parent;
                let (add, rem) = if changed { (Some(new_parent.as_str()), Some(old_parent.as_str())) } else { (None, None) };
                let mut new = push::rename_move(access, &item.id, &cname, add, rem)?;
                if synced {
                    new.head_rev_ms =
                        drive::head_revision_ms(access, &new.id)?.filter(|r| *r <= base_mod + db::TIME_TOLERANCE_MS);
                    sig = Some(new.clone());
                }
                state::apply_move(conn, m.node, parent_node, name, &new.name, local.get(&m.to).map(|l| l.ino), sig.as_ref())?;
                new
            } else {
                item
            };
            state::rekey(base, &m.from, &m.to);
            state::rekey(cloud, &m.from, &m.to);
            if let (Some(n), Some(b)) = (&sig, base.get_mut(&m.to)) {
                b.cl = state::cl_of(n);
            }
            cloud.insert(m.to.clone(), moved);
        }
        state::MoveSide::Cloud => {
            if apply_it {
                let to = Path::new(local_dir).join(&m.to);
                if let Some(d) = to.parent() {
                    std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
                }
                if to.symlink_metadata().is_ok() {
                    return Err(format!("exists: {}", to.display()));
                }
                std::fs::rename(Path::new(local_dir).join(&m.from), &to).map_err(|e| e.to_string())?;
                let cname = cloud.get(&m.to).map(|i| i.name.clone()).ok_or("no cloud item")?;
                state::apply_move(conn, m.node, parent_node, name, &cname, None, None)?;
            }
            state::rekey(base, &m.from, &m.to);
            state::rekey(local, &m.from, &m.to);
        }
    }
    Ok(true)
}

fn pass(o: &Opts) -> Result<(), String> {
    let (policy, apply_it) = (o.policy, o.apply_it);
    let (sub, local_dir): (&str, &str) = (&o.sub, &o.local_dir);
    let home = std::env::var("HOME").map_err(|e| e.to_string())?;
    let dir = format!("{home}/.config/culumbus");
    let rd = |f: &str| std::fs::read_to_string(format!("{dir}/{f}")).map_err(|e| e.to_string());
    let c = auth::load_client(&rd("client.json")?)?;
    let t: serde_json::Value = serde_json::from_str(&rd("token.json")?).map_err(|e| e.to_string())?;
    // access token живёт около часа: берём новый на каждый проход
    let access = auth::refresh(&c, t["refresh_token"].as_str().ok_or("no refresh_token")?)?;
    let root = tree::root_id(&access)?;
    let mut conn = state::open_db(&format!("{dir}/state.db"))?;
    let (items, how) = cache::refresh(&mut conn, &culumbus::provider::Google::new(access.clone()), 1, std::env::var_os("CULUMBUS_FULL").is_some())?;
    eprintln!("drive listing: {how}, {} items", items.len());
    let tr = tree::build(&items, &root, "office");
    let pre = format!("{sub}/");
    let sub_id = tr
        .list
        .iter()
        .find(|(_, p)| *p == sub)
        .map(|(i, _)| i.id.clone())
        .ok_or("drive folder not found")?;
    let mut cloud: HashMap<String, drive::Item> = tr
        .list
        .iter()
        .filter_map(|(i, p)| p.strip_prefix(pre.as_str()).map(|r| (r.to_string(), (*i).clone())))
        .collect();
    let (mut local, _) = scan::scan(Path::new(local_dir)).map_err(|e| e.to_string())?;
    let mut base = state::load_base(&conn)?;
    state::backfill_inodes(&conn, &mut base, &local)?;
    // документ, у которого время разошлось с базой: уточняем по головной ревизии (запрос только для таких)
    for (p, it) in cloud.iter_mut() {
        if let Some(b) = base.get(p) {
            if it.is_gdoc() && (b.cl.modified_ms - it.modified_ms).abs() >= db::TIME_TOLERANCE_MS {
                it.head_rev_ms = drive::head_revision_ms(&access, &it.id)?;
            }
        }
    }
    // переименования и перемещения идут до плана: узел опознан по cl_id/inode, это не «удалить + создать»
    let moves = {
        let cref: HashMap<String, &drive::Item> = cloud.iter().map(|(k, v)| (k.clone(), v)).collect();
        state::detect_moves(&base, &cref, &local)
    };
    let mut moved_n = 0;
    for m in &moves {
        println!("  Move({:?})  {} -> {}", m.side, m.from, m.to);
        // ошибка прерывает проход: откат к «удалить + создать» после сбоя сети мог бы выбросить документ в корзину
        if do_move(&access, &conn, m, &mut base, &mut cloud, &mut local, &sub_id, local_dir, apply_it)? {
            moved_n += 1;
        } else {
            println!("    not movable here, left to the plan");
        }
    }
    let plan = {
        let cref: HashMap<String, &drive::Item> = cloud.iter().map(|(k, v)| (k.clone(), v)).collect();
        state::plan(&base, &cref, &local)
    };
    let mut n: BTreeMap<String, usize> = BTreeMap::new();
    for (_, a) in &plan {
        *n.entry(format!("{a:?}")).or_default() += 1;
    }
    if moved_n > 0 {
        println!("moves: {moved_n}{}", if apply_it { " applied" } else { " (dry run)" });
    }
    println!(
        "plan: base {}, cloud {}, local {}; {}",
        base.len(),
        cloud.len(),
        local.len(),
        n.iter().map(|(k, v)| format!("{k}: {v}")).collect::<Vec<_>>().join(", ")
    );

    // Действие плана -> шаги. Конфликт раскрывается политикой; пустые шаги = пропуск.
    let mut skipped: Vec<String> = vec![];
    let mut jobs: Vec<(String, String, Vec<Step>)> = vec![];
    // документ в облаке, правленый совсем недавно, ещё досохраняется: действия над ним откладываем на следующий проход
    let quiet_ms: i64 = std::env::var("CULUMBUS_QUIET").ok().and_then(|v| v.parse::<i64>().ok()).unwrap_or(30) * 1000;
    let now_ms = now() as i64 * 1000;
    for (p, a) in &plan {
        let quiet = !matches!(a, Action::Nothing | Action::Upload)
            && cloud.get(p).map_or(false, |it| it.is_gdoc() && now_ms - it.modified_ms < quiet_ms);
        let st = match a {
            Action::Nothing => continue,
            Action::Download => vec![Step::Download],
            Action::Upload => vec![Step::Upload],
            Action::TrashCloud => vec![Step::TrashCloud],
            Action::TrashLocal => vec![Step::TrashLocal],
            Action::Forget => vec![Step::Forget],
            Action::Conflict(Kind::LocalEditUnsync) => vec![],
            Action::Conflict(_) => conflict::steps(policy, local.contains_key(p), cloud.contains_key(p)),
        };
        let st = if quiet { vec![] } else { st };
        if st.is_empty() {
            skipped.push(if quiet {
                format!("{p}: {a:?} (document still changing, next pass)")
            } else {
                format!("{p}: {a:?} (policy {policy:?})")
            });
        }
        jobs.push((p.clone(), format!("{a:?}"), st));
    }
    for (p, a, st) in jobs.iter().take(50) {
        if st.is_empty() {
            println!("  {a}  {p}  -> skip");
        } else {
            println!("  {a}  {p}  -> {st:?}");
        }
    }
    let dels = jobs
        .iter()
        .flat_map(|(_, _, s)| s)
        .filter(|s| matches!(s, Step::TrashCloud | Step::TrashLocal))
        .count();
    if dels > 100 || dels * 5 > base.len() {
        return Err(format!("mass delete guard: {dels} deletions vs base {}; refusing", base.len()));
    }
    if !apply_it {
        println!("dry run; policy {policy:?}; add --apply to execute");
        return Ok(());
    }

    let stamp = now();
    let cdir = PathBuf::from(&home).join(".local/share/culumbus/conflicts").join(format!("conflict-{stamp}"));
    let mut touched: Vec<String> = vec![];
    let mut gone: Vec<i64> = vec![];
    let mut sig: HashMap<String, scan::Local> = HashMap::new();
    let mut errs: Vec<String> = vec![];
    for (p, _, steps) in &jobs {
        let dest = Path::new(local_dir).join(p);
        for s in steps {
            let r: Result<(), String> = (|| {
                match s {
                    Step::Download => {
                        let mut it = cloud.get(p).ok_or("no cloud item")?.clone();
                        // ревизию читаем ДО скачивания: правка между запросами тогда даст лишнюю перекачку, а не потерянную правку
                        if it.head_rev_ms.is_none() {
                            it.head_rev_ms = rev_for(&access, &it)?;
                        }
                        if fetch(&access, &it, &dest)? {
                            cloud.insert(p.clone(), it);
                            touched.push(p.clone());
                        } else {
                            skipped.push(format!("{p}: unsupported google type"));
                        }
                    }
                    Step::SaveCloud => {
                        let it = cloud.get(p).ok_or("no cloud item")?.clone();
                        fetch(&access, &it, &cdir.join("cloud").join(p))?;
                    }
                    Step::SaveLocal => {
                        if dest.is_dir() {
                            return Err("folder conflict not handled".into());
                        }
                        let to = cdir.join("local").join(p);
                        if let Some(d) = to.parent() {
                            std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
                        }
                        std::fs::copy(&dest, &to).map_err(|e| e.to_string())?;
                    }
                    Step::RenameLocal => {
                        let to = Path::new(local_dir).join(conflict::conflict_name(p, stamp));
                        std::fs::rename(&dest, &to).map_err(|e| e.to_string())?;
                    }
                    Step::Upload => {
                        let l = local.get(p).ok_or("local item vanished")?;
                        let (pp, name) = match p.rsplit_once('/') {
                            Some((pp, n)) => (pp, n),
                            None => ("", p.as_str()),
                        };
                        let parent_id = if pp.is_empty() {
                            sub_id.clone()
                        } else {
                            cloud.get(pp).ok_or("cloud parent missing")?.id.clone()
                        };
                        let item = if l.dir {
                            push::create_folder(&access, name, &parent_id)?
                        } else {
                            match cloud.get(p).cloned() {
                                Some(e) => push::update_content(&access, &e.id, &dest)?,
                                None => {
                                    // облачный файл удалён, база помнит старый узел: заменяем новым
                                    if let Some(b) = base.get(p) {
                                        gone.push(b.node);
                                    }
                                    push::create_file(&access, name, &parent_id, &dest)?
                                }
                            }
                        };
                        let mut item = item;
                        item.head_rev_ms = rev_for(&access, &item)?;
                        cloud.insert(p.clone(), item);
                        sig.insert(p.clone(), l.clone());
                        touched.push(p.clone());
                    }
                    Step::TrashCloud => {
                        let it = cloud.get(p).ok_or("no cloud item")?.clone();
                        if it.is_folder() {
                            skipped.push(format!("{p}: folder trash not applied"));
                            return Ok(());
                        }
                        push::trash(&access, &it.id)?;
                        gone.push(base.get(p).ok_or("no base")?.node);
                    }
                    Step::TrashLocal => {
                        if dest.is_dir() {
                            skipped.push(format!("{p}: folder trash not applied"));
                            return Ok(());
                        }
                        trash::delete(&dest).map_err(|e| e.to_string())?;
                        gone.push(base.get(p).ok_or("no base")?.node);
                    }
                    Step::Forget => {
                        if let Some(b) = base.get(p) {
                            gone.push(b.node);
                        }
                    }
                }
                Ok(())
            })();
            if let Err(e) = r {
                errs.push(format!("{p}: {s:?}: {e}"));
                break; // после сбоя сохранения копии разрушающие шаги не выполняем
            }
        }
    }

    for id in &gone {
        conn.execute("DELETE FROM nodes WHERE id=?1", [id]).map_err(|e| e.to_string())?;
    }
    let (local2, _) = scan::scan(Path::new(local_dir)).map_err(|e| e.to_string())?;
    let mut need: BTreeSet<String> = BTreeSet::new();
    for p in &touched {
        let mut acc = String::new();
        for part in p.split('/') {
            if !acc.is_empty() {
                acc.push('/');
            }
            acc.push_str(part);
            need.insert(acc.clone());
        }
    }
    let rows: Vec<_> = need
        .iter()
        .filter_map(|p| Some((p.clone(), cloud.get(p)?, sig.get(p).or_else(|| local2.get(p))?)))
        .collect();
    state::record(&mut conn, 1, &rows)?;
    println!(
        "applied: recorded {}, deleted from base {}, skipped {}, errors {}",
        touched.len(),
        gone.len(),
        skipped.len(),
        errs.len()
    );
    if cdir.exists() {
        println!("conflict copies: {}", cdir.display());
    }
    for s in skipped.iter().chain(errs.iter()).take(10) {
        println!("  {s}");
    }
    Ok(())
}

fn main() -> Result<(), String> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let apply_it = args.iter().any(|a| a == "--apply");
    args.retain(|a| a != "--apply");
    let mut opt = |name: &str| -> Result<Option<String>, String> {
        match args.iter().position(|a| a == name) {
            Some(i) if i + 1 < args.len() => {
                args.remove(i);
                Ok(Some(args.remove(i)))
            }
            Some(_) => Err(format!("{name} needs a value")),
            None => Ok(None),
        }
    };
    let policy = opt("--on-conflict")?.map(|s| s.parse::<Policy>()).transpose()?.unwrap_or(Policy::Ask);
    let every: Option<u64> = opt("--loop")?.map(|s| s.parse::<u64>().map_err(|e| e.to_string())).transpose()?;
    let [sub, local_dir] = <[String; 2]>::try_from(args)
        .map_err(|_| "usage: sync [--apply] [--on-conflict P] [--loop SEC] <drive subpath> <local dir>".to_string())?;
    let o = Opts { sub, local_dir, policy, apply_it };
    let Some(secs) = every else { return pass(&o) };

    let stop = PathBuf::from(std::env::var("HOME").map_err(|e| e.to_string())?).join(".config/culumbus/stop");
    let _ = std::fs::remove_file(&stop);
    loop {
        println!("-- pass {}", now());
        if let Err(e) = pass(&o) {
            println!("pass failed: {e}"); // сеть и прочее не завершают цикл
        }
        for _ in 0..secs {
            if stop.exists() {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        if stop.exists() {
            let _ = std::fs::remove_file(&stop);
            println!("stop file seen; exiting");
            return Ok(());
        }
    }
}
