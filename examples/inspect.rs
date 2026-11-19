//! cargo run --example inspect -- GoogleFileDoc 2>/dev/null
//! Для элемента с таким именем в state.db: версия/время/размер в базе и сейчас в облаке (3 чтения с паузой 5 с).
use culumbus::{auth, push};

fn main() -> Result<(), String> {
    let name = std::env::args().nth(1).ok_or("usage: inspect <cl_items.name>")?;
    let dir = format!("{}/.config/culumbus", std::env::var("HOME").map_err(|e| e.to_string())?);
    let rd = |f: &str| std::fs::read_to_string(format!("{dir}/{f}")).map_err(|e| e.to_string());
    let c = auth::load_client(&rd("client.json")?)?;
    let t: serde_json::Value = serde_json::from_str(&rd("token.json")?).map_err(|e| e.to_string())?;
    let access = auth::refresh(&c, t["refresh_token"].as_str().ok_or("no refresh_token")?)?;
    let db = rusqlite::Connection::open(format!("{dir}/state.db")).map_err(|e| e.to_string())?;
    let (id, v, m, s): (String, Option<i64>, i64, Option<i64>) = db
        .query_row(
            "SELECT cl_id,version,modified_ms,size FROM cl_items WHERE name=?1",
            [&name],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .map_err(|e| e.to_string())?;
    println!("base : version {v:?} modified_ms {m} size {s:?}");
    for n in 1..=3 {
        let it = push::get_item(&access, &id)?;
        println!("cloud{n}: version {:?} modified_ms {} size {:?}", it.version, it.modified_ms, it.size);
        if n < 3 {
            std::thread::sleep(std::time::Duration::from_secs(5));
        }
    }
    Ok(())
}
