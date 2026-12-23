//! Server functions: called from the browser, executed on the server.

use leptos::prelude::*;

use crate::model::State;

/// Catalog and shopping list.
#[server]
pub async fn get_state() -> Result<State, ServerFnError> {
    let mut state = crate::db::run(|conn| crate::db::load_state(conn)).await?;
    state.problems = crate::notify::problems();
    Ok(state)
}

/// The log of the list, newest first (the last month).
#[server]
pub async fn get_log() -> Result<Vec<crate::model::LogEntry>, ServerFnError> {
    crate::db::run(|conn| crate::db::load_log(conn)).await
}

/// Puts a product on the list by name (creating it if new), in `area` if given.
#[server]
pub async fn add_product(name: String, area: Option<i64>) -> Result<(), ServerFnError> {
    crate::db::run(move |conn| crate::db::add_product(conn, &name, area)).await
}

/// Puts a catalog product back on the list; an empty name deletes it.
#[server]
pub async fn put_back(id: i64, name: String) -> Result<(), ServerFnError> {
    crate::db::run(move |conn| crate::db::put_back(conn, id, &name)).await
}

/// "Tutti in lista": puts the given catalog products on the list; returns
/// those actually put on it, for undoing.
#[server]
pub async fn put_back_all(ids: Vec<i64>) -> Result<Vec<i64>, ServerFnError> {
    crate::db::run(move |conn| crate::db::put_back_all(conn, &ids)).await
}

/// Undoes "tutti in lista".
#[server]
pub async fn unlist_all(ids: Vec<i64>) -> Result<(), ServerFnError> {
    crate::db::run(move |conn| crate::db::unlist_all(conn, &ids)).await
}

/// Undoes "taken": puts the product back on the list.
#[server]
pub async fn restore_product(id: i64) -> Result<(), ServerFnError> {
    crate::db::run(move |conn| crate::db::restore(conn, id)).await
}

/// "Non ora": hides the suggestion of a product for `days` days.
#[server]
pub async fn postpone_product(id: i64, days: i64) -> Result<(), ServerFnError> {
    crate::db::run(move |conn| crate::db::postpone(conn, id, days)).await
}

/// Undoes "put back on the list" (see `db::unlist`).
#[server]
pub async fn unlist_product(id: i64) -> Result<(), ServerFnError> {
    crate::db::run(move |conn| crate::db::unlist(conn, id)).await
}

/// Undoes "non ora".
#[server]
pub async fn unpostpone_product(id: i64) -> Result<(), ServerFnError> {
    crate::db::run(move |conn| crate::db::unpostpone(conn, id)).await
}

/// Renames a product; fails if another product already has that name.
#[server]
pub async fn rename_product(id: i64, name: String) -> Result<(), ServerFnError> {
    match crate::db::run(move |conn| crate::db::rename(conn, id, &name)).await? {
        None => Ok(()),
        Some(taken) => Err(ServerFnError::new(format!("Esiste già un prodotto chiamato \"{taken}\""))),
    }
}

/// "Accantona": out of the current shopping, back on the list when it is over.
#[server]
pub async fn hold_product(id: i64) -> Result<(), ServerFnError> {
    crate::db::run(move |conn| crate::db::hold(conn, id)).await
}

/// Puts a product on hold back into the current shopping.
#[server]
pub async fn unhold_product(id: i64) -> Result<(), ServerFnError> {
    crate::db::run(move |conn| crate::db::unhold(conn, id)).await
}

/// Marks a product as bought.
#[server]
pub async fn take_product(id: i64) -> Result<(), ServerFnError> {
    crate::db::run(move |conn| crate::db::take(conn, id)).await
}

// ---------------------------------------------------------------------------
// Areas and shops (`/aree`)

/// Areas, and shops with their sequence.
#[server]
pub async fn get_areas() -> Result<crate::model::Areas, ServerFnError> {
    crate::db::run(|conn| crate::areas::load(conn)).await
}

/// The products of an area; `None`: those without one.
#[server]
pub async fn get_area_products(
    area: Option<i64>,
) -> Result<Vec<crate::model::AreaProduct>, ServerFnError> {
    crate::db::run(move |conn| crate::areas::products(conn, area)).await
}

/// Creates an area, or renames area `id`.
#[server]
pub async fn save_area(id: Option<i64>, name: String) -> Result<(), ServerFnError> {
    use crate::areas::{Named, save_name};
    crate::db::run(move |conn| save_name(conn, Named::Area, id, &name))
        .await?
        .map(|_| ())
        .map_err(ServerFnError::new)
}

/// Creates a shop, or renames shop `id`; returns its id.
#[server]
pub async fn save_shop(id: Option<i64>, name: String) -> Result<i64, ServerFnError> {
    use crate::areas::{Named, save_name};
    crate::db::run(move |conn| save_name(conn, Named::Shop, id, &name))
        .await?
        .map_err(ServerFnError::new)
}

/// Deletes an area; fails if it still has products.
#[server]
pub async fn delete_area(id: i64) -> Result<(), ServerFnError> {
    crate::db::run(move |conn| crate::areas::delete_area(conn, id))
        .await?
        .map_err(ServerFnError::new)
}

/// Deletes a shop and its sequence.
#[server]
pub async fn delete_shop(id: i64) -> Result<(), ServerFnError> {
    crate::db::run(move |conn| crate::areas::delete_shop(conn, id)).await
}

/// Moves an area by `by` places in the sequence of a shop.
#[server]
pub async fn move_area(shop: i64, area: i64, by: i64) -> Result<(), ServerFnError> {
    crate::db::run(move |conn| crate::areas::move_area(conn, shop, area, by)).await
}

/// Moves a product to another area.
#[server]
pub async fn set_product_area(product: i64, area: i64) -> Result<(), ServerFnError> {
    crate::db::run(move |conn| crate::areas::set_product_area(conn, product, area)).await
}
