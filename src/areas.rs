//! Areas of the shops (fruit, bread, frozen food...) and their sequence in each
//! shop, in SQLite (server only).
//!
//! Every product has its own area (`product_areas`). The old number of the products
//! (`spesa.category`) is no longer shown nor changed by the app: it only chooses the
//! area of those that come without one (from before the areas, from other programs). The areas are the same for all shops; each shop has its own sequence.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::db::normalize_name;
use crate::model::{Area, AreaProduct, Areas, CATEGORIES, Shop};

/// `areas.category`: the reference category an initial area comes from, NULL for
/// those added by the user. `shop_areas`: only the areas moved at least once are
/// in it, see [`order_of`].
const TABLES: &str = "
CREATE TABLE IF NOT EXISTS areas (
	id INTEGER PRIMARY KEY AUTOINCREMENT,
	name TEXT UNIQUE NOT NULL COLLATE NOCASE,
	category INTEGER UNIQUE
);
CREATE TABLE IF NOT EXISTS product_areas (
	spesa_id INTEGER PRIMARY KEY,
	area_id INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS shops (
	id INTEGER PRIMARY KEY AUTOINCREMENT,
	name TEXT UNIQUE NOT NULL COLLATE NOCASE
);
CREATE TABLE IF NOT EXISTS shop_areas (
	shop_id INTEGER NOT NULL,
	area_id INTEGER NOT NULL,
	position INTEGER NOT NULL,
	PRIMARY KEY (shop_id, area_id)
);
";

/// SQL for the reference category the number in `column` falls into (66 -> 65),
/// as the old numbers were grouped. A number that is really text counts as 0.
fn reference_sql(column: &str) -> String {
    let cases: String = CATEGORIES
        .iter()
        .rev()
        .map(|(value, _)| format!(" WHEN CAST({column} AS INTEGER) >= {value} THEN {value}"))
        .collect();
    format!("CASE{cases} ELSE {} END", CATEGORIES[0].0)
}

/// Creates the missing tables; the first time, also the areas, from the reference
/// categories. Then gives an area to the products without one. New products get
/// theirs from a trigger, whoever creates them (app, Alexa, Python app, `sqlite3`).
pub fn ensure_schema(conn: &Connection) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    let first_time = !tx
        .prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name='areas'")?
        .exists([])?;
    tx.execute_batch(TABLES)?;
    if first_time {
        for (category, name) in CATEGORIES {
            tx.execute("INSERT INTO areas (name, category) VALUES (?, ?)", params![name, category])?;
        }
    }
    tx.execute_batch(&format!(
        "INSERT OR IGNORE INTO product_areas (spesa_id, area_id)
             SELECT s.id, a.id FROM spesa s JOIN areas a ON a.category = {existing};
         DROP TRIGGER IF EXISTS spesa_area_insert;
         CREATE TRIGGER spesa_area_insert AFTER INSERT ON spesa
         BEGIN
             INSERT OR REPLACE INTO product_areas (spesa_id, area_id)
                 SELECT NEW.id, id FROM areas WHERE category = {new};
         END;
         CREATE TRIGGER IF NOT EXISTS spesa_area_delete AFTER DELETE ON spesa
         BEGIN
             DELETE FROM product_areas WHERE spesa_id = OLD.id;
         END;",
        existing = reference_sql("s.category"),
        new = reference_sql("NEW.category"),
    ))?;
    tx.commit()
}

/// The areas in the order of a shop: those never moved there (new shop, new area)
/// come last, in the order they were created.
fn order_of(conn: &Connection, shop: i64) -> rusqlite::Result<Vec<i64>> {
    conn.prepare(
        "SELECT a.id FROM areas a
         LEFT JOIN shop_areas s ON s.area_id = a.id AND s.shop_id = ?
         ORDER BY s.position IS NULL, s.position, a.id",
    )?
    .query_map([shop], |r| r.get(0))?
    .collect()
}

/// Areas and shops, for the page `/aree`.
pub fn load(conn: &Connection) -> rusqlite::Result<Areas> {
    let areas = conn
        .prepare(
            "SELECT id, name, (SELECT COUNT(*) FROM product_areas p WHERE p.area_id = areas.id)
             FROM areas ORDER BY id",
        )?
        .query_map([], |r| Ok(Area { id: r.get(0)?, name: r.get(1)?, products: r.get(2)? }))?
        .collect::<rusqlite::Result<_>>()?;
    let unassigned = conn.query_row(
        "SELECT COUNT(*) FROM spesa WHERE id NOT IN (SELECT spesa_id FROM product_areas)",
        [],
        |r| r.get(0),
    )?;
    Ok(Areas { areas, shops: shops(conn)?, unassigned })
}

/// Id and name of the areas, in the order they were created.
pub fn names(conn: &Connection) -> rusqlite::Result<Vec<(i64, String)>> {
    conn.prepare("SELECT id, name FROM areas ORDER BY id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect()
}

/// The shops by name, each with its sequence.
pub fn shops(conn: &Connection) -> rusqlite::Result<Vec<Shop>> {
    let names: Vec<(i64, String)> = conn
        .prepare("SELECT id, name FROM shops ORDER BY name")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    names
        .into_iter()
        .map(|(id, name)| Ok(Shop { id, name, order: order_of(conn, id)? }))
        .collect()
}

/// The products of an area, by name; `None`: those without an area.
pub fn products(conn: &Connection, area: Option<i64>) -> rusqlite::Result<Vec<AreaProduct>> {
    conn.prepare(
        "SELECT s.id, CAST(s.name AS TEXT) FROM spesa s
         LEFT JOIN product_areas p ON p.spesa_id = s.id
         WHERE p.area_id IS ? ORDER BY s.name COLLATE NOCASE",
    )?
    .query_map([area], |r| Ok(AreaProduct { id: r.get(0)?, name: r.get(1)? }))?
    .collect()
}

/// Moves a product to another area (nothing if either no longer exists).
pub fn set_product_area(conn: &Connection, product: i64, area: i64) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO product_areas (spesa_id, area_id)
         SELECT s.id, a.id FROM spesa s, areas a WHERE s.id = ? AND a.id = ?",
        params![product, area],
    )?;
    Ok(())
}

/// Moves an area by `by` places in the sequence of a shop (-1: one earlier),
/// stopping at the ends. Relative, so that quick taps add up.
pub fn move_area(conn: &mut Connection, shop: i64, area: i64, by: i64) -> rusqlite::Result<()> {
    // locked from the start: two moves at the same time must not read the same order
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !tx.prepare("SELECT 1 FROM shops WHERE id=?")?.exists([shop])? {
        return Ok(());
    }
    let mut order = order_of(&tx, shop)?;
    let Some(from) = order.iter().position(|id| *id == area) else { return Ok(()) };
    let to = (from as i64).saturating_add(by).clamp(0, order.len() as i64 - 1) as usize;
    order.remove(from);
    order.insert(to, area);
    for (position, id) in order.iter().enumerate() {
        tx.execute(
            "INSERT OR REPLACE INTO shop_areas (shop_id, area_id, position) VALUES (?, ?, ?)",
            params![shop, id, position as i64],
        )?;
    }
    tx.commit()
}

/// What has a name the user chooses: areas and shops.
#[derive(Clone, Copy)]
pub enum Named {
    Area,
    Shop,
}

impl Named {
    fn table(self) -> &'static str {
        match self {
            Named::Area => "areas",
            Named::Shop => "shops",
        }
    }

    fn already_there(self, name: &str) -> String {
        match self {
            Named::Area => format!("Esiste già un'area chiamata \"{name}\""),
            Named::Shop => format!("Esiste già un negozio chiamato \"{name}\""),
        }
    }
}

/// Creates an area or a shop, returning its id, or renames `id`. The inner error
/// is a message for the user (empty name, name already used).
pub fn save_name(
    conn: &Connection,
    what: Named,
    id: Option<i64>,
    name: &str,
) -> rusqlite::Result<Result<i64, String>> {
    let name = normalize_name(name);
    if name.is_empty() {
        return Ok(Err("Scrivi un nome".into()));
    }
    let table = what.table();
    let used: Option<String> = conn
        .query_row(
            &format!("SELECT name FROM {table} WHERE name = ? AND id IS NOT ?"),
            params![name, id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(used) = used {
        return Ok(Err(what.already_there(&used)));
    }
    match id {
        Some(id) => {
            conn.execute(&format!("UPDATE {table} SET name = ? WHERE id = ?"), params![name, id])?;
            Ok(Ok(id))
        }
        None => {
            conn.execute(&format!("INSERT INTO {table} (name) VALUES (?)"), [name])?;
            Ok(Ok(conn.last_insert_rowid()))
        }
    }
}

/// Deletes an area, only if it has no products (inner error: message for the user).
pub fn delete_area(conn: &mut Connection, id: i64) -> rusqlite::Result<Result<(), String>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if tx.prepare("SELECT 1 FROM product_areas WHERE area_id=?")?.exists([id])? {
        return Ok(Err("Prima sposta i prodotti di quest'area in un'altra".into()));
    }
    tx.execute("DELETE FROM shop_areas WHERE area_id=?", [id])?;
    tx.execute("DELETE FROM areas WHERE id=?", [id])?;
    tx.commit()?;
    Ok(Ok(()))
}

/// Deletes a shop and its sequence.
pub fn delete_shop(conn: &mut Connection, id: i64) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    tx.execute("DELETE FROM shop_areas WHERE shop_id=?", [id])?;
    tx.execute("DELETE FROM shops WHERE id=?", [id])?;
    tx.commit()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    fn insert(conn: &Connection, name: &str, category: &str) -> i64 {
        conn.execute(
            "INSERT INTO spesa (name, quantity, category, count, toTake) VALUES (?, 0, ?, 0, 0)",
            [name, category],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    fn area_of(conn: &Connection, product: i64) -> Option<String> {
        conn.query_row(
            "SELECT a.name FROM product_areas p JOIN areas a ON a.id = p.area_id WHERE spesa_id=?",
            [product],
            |r| r.get(0),
        )
        .optional()
        .unwrap()
    }

    fn id_of(conn: &Connection, area: &str) -> i64 {
        conn.query_row("SELECT id FROM areas WHERE name=?", [area], |r| r.get(0)).unwrap()
    }

    /// A database from before the areas, with some products, then upgraded.
    fn upgraded() -> (Connection, [i64; 3]) {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(db::CREATE_TABLES).unwrap();
        let ids = [insert(&conn, "Mele", "63"), insert(&conn, "Colla", "?"), insert(&conn, "Pane", "35")];
        db::ensure_schema(&conn).unwrap();
        (conn, ids)
    }

    #[test]
    fn products_start_in_the_area_of_their_number() {
        let (conn, [mele, colla, pane]) = upgraded();
        assert_eq!(area_of(&conn, mele).as_deref(), Some("Verdure"));
        assert_eq!(area_of(&conn, colla).as_deref(), Some("Varie"));
        assert_eq!(area_of(&conn, pane).as_deref(), Some("Pane"));
        // new ones too, and from then on the number does not matter
        let gelato = insert(&conn, "Gelato", "79");
        assert_eq!(area_of(&conn, gelato).as_deref(), Some("Surgelati"));
        conn.execute("UPDATE spesa SET category=0 WHERE id=?", [gelato]).unwrap();
        assert_eq!(area_of(&conn, gelato).as_deref(), Some("Surgelati"));
        // a deleted product leaves nothing behind
        conn.execute("DELETE FROM spesa WHERE id=?", [gelato]).unwrap();
        assert_eq!(area_of(&conn, gelato), None);
    }

    #[test]
    fn adding_with_and_without_an_area() {
        let (conn, [mele, ..]) = upgraded();
        db::add_product(&conn, "Mele", None).unwrap();
        assert_eq!(area_of(&conn, mele).as_deref(), Some("Verdure")); // keeps its own
        db::add_product(&conn, "Mele", Some(id_of(&conn, "Freddi"))).unwrap();
        assert_eq!(area_of(&conn, mele).as_deref(), Some("Freddi"));
        db::add_product(&conn, "Nuovo", None).unwrap();
        let nuovo = conn.query_row("SELECT id FROM spesa WHERE name='Nuovo'", [], |r| r.get(0)).unwrap();
        assert_eq!(area_of(&conn, nuovo).as_deref(), Some("Varie"));
        db::add_product(&conn, "Riso", Some(id_of(&conn, "Pasta"))).unwrap();
        let riso = conn.query_row("SELECT id FROM spesa WHERE name='Riso'", [], |r| r.get(0)).unwrap();
        assert_eq!(area_of(&conn, riso).as_deref(), Some("Pasta"));
    }

    #[test]
    fn restarting_keeps_the_changes() {
        let (mut conn, [mele, _, pane]) = upgraded();
        let frutta = save_name(&conn, Named::Area, None, " Frutta ").unwrap().unwrap();
        set_product_area(&conn, mele, frutta).unwrap();
        let bread = id_of(&conn, "Pane");
        assert!(delete_area(&mut conn, bread).unwrap().is_err()); // it has a product
        set_product_area(&conn, pane, frutta).unwrap();
        delete_area(&mut conn, bread).unwrap().unwrap();

        db::ensure_schema(&conn).unwrap();
        assert_eq!(area_of(&conn, mele).as_deref(), Some("Frutta"));
        let data = load(&conn).unwrap();
        assert_eq!(data.areas.len(), CATEGORIES.len()); // one more, one less
        assert!(data.areas.iter().all(|a| a.name != "Pane"));
        assert_eq!(data.areas.iter().find(|a| a.id == frutta).unwrap().products, 2);

        // the area of number 35 is gone: a new product with it has none
        assert_eq!(data.unassigned, 0);
        let focaccia = insert(&conn, "Focaccia", "35");
        assert_eq!(load(&conn).unwrap().unassigned, 1);
        assert_eq!(products(&conn, None).unwrap()[0].id, focaccia);
        assert_eq!(products(&conn, Some(frutta)).unwrap().len(), 2);
    }

    #[test]
    fn each_shop_has_its_sequence() {
        let (mut conn, _) = upgraded();
        let a = save_name(&conn, Named::Shop, None, "Esselunga").unwrap().unwrap();
        let b = save_name(&conn, Named::Shop, None, "Lidl").unwrap().unwrap();
        let start = order_of(&conn, a).unwrap();
        let (verdure, last) = (id_of(&conn, "Verdure"), *start.last().unwrap());

        move_area(&mut conn, a, verdure, -100).unwrap();
        move_area(&mut conn, a, last, 1).unwrap(); // already last
        move_area(&mut conn, a, start[0], 1).unwrap();
        let order = order_of(&conn, a).unwrap();
        assert_eq!(order[..3], [verdure, start[1], start[0]]);
        assert_eq!(order.last(), Some(&last));
        assert_eq!(order_of(&conn, b).unwrap(), start); // the other shop is as before

        // a new area goes last everywhere
        let frutta = save_name(&conn, Named::Area, None, "Frutta").unwrap().unwrap();
        assert_eq!(order_of(&conn, a).unwrap().last(), Some(&frutta));
        assert_eq!(order_of(&conn, b).unwrap().last(), Some(&frutta));

        move_area(&mut conn, 99, verdure, 1).unwrap(); // no such shop
        delete_shop(&mut conn, a).unwrap();
        let left: i64 = conn.query_row("SELECT COUNT(*) FROM shop_areas", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn names_are_unique() {
        let (conn, _) = upgraded();
        assert!(save_name(&conn, Named::Area, None, "verdure").unwrap().is_err());
        assert!(save_name(&conn, Named::Area, None, "  ").unwrap().is_err());
        let id = id_of(&conn, "Verdure");
        assert_eq!(save_name(&conn, Named::Area, Some(id), "VERDURE").unwrap(), Ok(id)); // itself
        assert!(save_name(&conn, Named::Area, Some(id), "Pane").unwrap().is_err());
        assert!(save_name(&conn, Named::Shop, None, "Pane").unwrap().is_ok()); // a shop may
    }
}
