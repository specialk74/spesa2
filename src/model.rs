//! Types and pure logic shared by the server and the browser (WASM).

use serde::{Deserialize, Serialize};

/// A product of the catalog.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Product {
    pub id: i64,
    pub name: String,
    /// How many times the product has been put on the list.
    pub count: i64,
    /// Its area (`/aree`), if any.
    #[serde(default)]
    pub area: Option<i64>,
}

/// A product recently taken off the shopping list.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Removed {
    pub product: Product,
    /// When it was taken, already formatted ("oggi 10:32"); empty if unknown.
    pub when: String,
}

/// An entry of the log of the list (`/registro`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LogEntry {
    pub id: i64,
    /// When, already formatted ("oggi 10:32").
    pub when: String,
    pub product: String,
    /// "messo in lista", "preso"...
    pub action: String,
    /// "app", "Alexa", "Tutti in lista", "Annulla".
    pub source: String,
}

/// A product it is time to buy again, judging from when it was bought before.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Suggested {
    pub product: Product,
    /// Usual number of days between two purchases.
    pub every_days: i64,
    /// Days since the last purchase.
    pub days_ago: i64,
}

/// An area of the shops ("Verdure", "Surgelati"...), the same for all of them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Area {
    pub id: i64,
    pub name: String,
    /// How many products are in it.
    pub products: i64,
}

/// A shop, with its own sequence of the areas.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shop {
    pub id: i64,
    pub name: String,
    /// Ids of all the areas, in the order they are met in this shop.
    pub order: Vec<i64>,
}

/// Areas and shops (`/aree`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Areas {
    /// In the order they were created.
    pub areas: Vec<Area>,
    pub shops: Vec<Shop>,
    /// How many products have no area.
    pub unassigned: i64,
}

/// A product as listed in its area (`/aree`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AreaProduct {
    pub id: i64,
    pub name: String,
}

/// Everything the UI needs, loaded in a single request.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// Products *not* on the list, most frequently bought first.
    pub catalog: Vec<Product>,
    /// The shopping list, by name (the app orders it by area, see [`sort_list`]).
    pub list: Vec<Product>,
    /// Products taken most recently, newest first.
    pub removed: Vec<Removed>,
    /// Catalog products due to be bought again, most overdue first.
    pub suggested: Vec<Suggested>,
    /// "Accantonati": on the list but out of the current shopping, by name;
    /// they come back when it is over.
    #[serde(default)]
    pub held: Vec<Product>,
    /// Shoppings closed so far: when it grows, the shopping was just finished.
    #[serde(default)]
    pub sessions: i64,
    /// Id and name of the areas, in the order they were created.
    #[serde(default)]
    pub areas: Vec<(i64, String)>,
    /// The shops and their sequences of areas, for the order of the list.
    #[serde(default)]
    pub shops: Vec<Shop>,
    /// Things that stopped working (backup, Alexa...), shown at the top of the app.
    #[serde(default)]
    pub problems: Vec<String>,
}

// ---------------------------------------------------------------------------
// Purchase frequency

/// Seconds in a day.
pub const DAY: i64 = 86_400;
/// Purchases closer than this count as one (same shopping trip, mistakes).
const SAME_PURCHASE: i64 = DAY / 2;
/// How many of the most recent intervals are considered (habits change).
const RECENT_INTERVALS: usize = 5;

/// Usual time (seconds) between two purchases, given the purchase times in
/// ascending order: median of the most recent intervals, so that a single
/// unusual gap does not count much. `None` with fewer than two purchases.
pub fn usual_interval(times: &[i64]) -> Option<i64> {
    let mut purchases: Vec<i64> = Vec::new();
    for &t in times {
        match purchases.last_mut() {
            Some(last) if t - *last < SAME_PURCHASE => *last = t,
            _ => purchases.push(t),
        }
    }
    let gaps: Vec<i64> = purchases.windows(2).map(|w| w[1] - w[0]).collect();
    let mut recent = gaps[gaps.len().saturating_sub(RECENT_INTERVALS)..].to_vec();
    recent.sort_unstable();
    let n = recent.len();
    match n {
        0 => None,
        _ if n % 2 == 1 => Some(recent[n / 2]),
        _ => Some((recent[n / 2 - 1] + recent[n / 2]) / 2),
    }
}

/// A product is proposed again from 90% of its usual interval
/// (e.g. a weekly product after about 6 days).
pub fn is_due(last_purchase: i64, interval: i64, now: i64) -> bool {
    (now - last_purchase) * 10 >= interval * 9
}

/// "ogni settimana", "ogni 2 settimane", "ogni mese", "ogni 10 giorni"...
pub fn describe_every(days: i64) -> String {
    match days {
        ..=1 => "ogni giorno".into(),
        7 => "ogni settimana".into(),
        d if d % 7 == 0 && d <= 21 => format!("ogni {} settimane", d / 7),
        28..=31 => "ogni mese".into(),
        d if (56..=62).contains(&d) => "ogni 2 mesi".into(),
        d => format!("ogni {d} giorni"),
    }
}

/// "oggi", "ieri", "8 giorni fa".
pub fn describe_ago(days: i64) -> String {
    match days {
        ..=0 => "oggi".into(),
        1 => "ieri".into(),
        d => format!("{d} giorni fa"),
    }
}

/// The initial areas, each with the first of the old numbers of the products that
/// belong to it (0-9 "Varie", 10-14 "Scuola"...).
pub const CATEGORIES: &[(i64, &str)] = &[
    (0, "Varie"),
    (10, "Scuola"),
    (15, "Vestiti"),
    (20, "Pentole"),
    (25, "Cura della Persona"),
    (30, "Detersivi"),
    (35, "Pane"),
    (40, "Colazione"),
    (45, "Pasta"),
    (50, "Latte"),
    (55, "Succhi"),
    (60, "Verdure"),
    (65, "Freddi"),
    (70, "Carni"),
    (75, "Surgelati"),
];

/// Text colors of the areas on the shopping list (they were one every 5 numbers).
const GROUP_COLORS: [&str; 21] = [
    "rgb(0, 0, 0)",
    "rgb(128, 0, 0)",
    "rgb(255, 0, 0)",
    "rgb(0, 128, 0)",
    "rgb(0, 200, 0)",
    "rgb(0, 0, 128)",
    "rgb(0, 0, 255)",
    "rgb(128, 128, 0)",
    "rgb(128, 0, 128)",
    "rgb(0, 128, 128)",
    "rgb(255, 128, 128)",
    "rgb(255, 128, 0)",
    "rgb(0, 128, 255)",
    "rgb(64, 128, 170)",
    "rgb(170, 128, 64)",
    "rgb(0, 64, 128)",
    "rgb(64, 200, 128)",
    "rgb(128, 200, 64)",
    "rgb(64, 64, 128)",
    "rgb(64, 128, 64)",
    "rgb(128, 64, 64)",
];

/// Color of an area on the shopping list: the initial ones, created from
/// [`CATEGORIES`] (ids from 1), have the color their numbers had; those added later
/// share the colors left.
pub fn area_color(area: Option<i64>) -> &'static str {
    const FREE: [usize; 6] = [16, 17, 1, 18, 19, 20];
    let Some(id) = area.filter(|id| *id > 0) else { return GROUP_COLORS[0] };
    let index = id as usize - 1;
    match CATEGORIES.get(index) {
        Some((number, _)) => GROUP_COLORS[*number as usize / 5],
        None => GROUP_COLORS[FREE[(index - CATEGORIES.len()) % FREE.len()]],
    }
}

/// Orders the shopping list by area, in the given sequence of areas, then by name;
/// products without an area last.
pub fn sort_list(list: &mut [Product], order: &[i64]) {
    list.sort_by_cached_key(|p| {
        let place = order.iter().position(|a| Some(*a) == p.area);
        (place.unwrap_or(usize::MAX), p.name.to_lowercase(), p.id)
    });
}

fn contains_ci(haystack: &str, needle: &str) -> bool {
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

/// Products whose name contains `query` (case-insensitive), at most `limit`.
pub fn suggest_products<'a>(catalog: &'a [Product], query: &str, limit: usize) -> Vec<&'a Product> {
    let query = query.trim();
    if query.is_empty() {
        return Vec::new();
    }
    catalog
        .iter()
        .filter(|p| contains_ci(&p.name, query))
        .take(limit)
        .collect()
}

/// Whether product `id` starts a new area in `list` (see [`sort_list`]): its area
/// differs from the one of the product before it.
pub fn starts_group(list: &[Product], id: i64) -> bool {
    match list.iter().position(|p| p.id == id) {
        Some(i) if i > 0 => list[i - 1].area != list[i].area,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn product(id: i64, name: &str, area: Option<i64>) -> Product {
        Product { id, name: name.into(), count: 0, area }
    }

    #[test]
    fn suggestions() {
        let catalog = vec![product(1, "Mozzarella", None), product(2, "Pane", None)];
        let found: Vec<_> = suggest_products(&catalog, "MOZZ", 10).iter().map(|p| p.id).collect();
        assert_eq!(found, vec![1]);
        assert!(suggest_products(&catalog, "  ", 10).is_empty());
    }

    #[test]
    fn list_by_area() {
        let mut list = vec![
            product(1, "pere", Some(12)),
            product(2, "Mele", Some(12)),
            product(3, "Pane", Some(7)),
            product(4, "Boh", None),
        ];
        let ids = |list: &[Product]| list.iter().map(|p| p.id).collect::<Vec<_>>();
        sort_list(&mut list, &[12, 7]);
        assert_eq!(ids(&list), [2, 1, 3, 4]);
        let gaps: Vec<_> = list.iter().map(|p| starts_group(&list, p.id)).collect();
        assert_eq!(gaps, [false, false, true, true]);
        assert!(!starts_group(&list, 99)); // not in the list
        sort_list(&mut list, &[7, 12]);
        assert_eq!(ids(&list), [3, 2, 1, 4]);

        assert_eq!(area_color(Some(12)), "rgb(0, 128, 255)"); // Verdure, as numbers 60-64
        assert_eq!(area_color(Some(16)), GROUP_COLORS[16]);
        assert_eq!(area_color(None), GROUP_COLORS[0]);
    }

    #[test]
    fn purchase_frequency() {
        let week = 7 * DAY;
        // weekly, with one late purchase: the median ignores it
        let t = [0, week, 2 * week, 5 * week, 6 * week, 7 * week];
        assert_eq!(usual_interval(&t), Some(week));
        // two takes on the same day count as one purchase
        assert_eq!(usual_interval(&[0, 3600, 30 * DAY, 30 * DAY + 60]), Some(30 * DAY - 3600 + 60));
        // only the last 5 intervals: monthly before, weekly now
        let mut t: Vec<i64> = (0..5).map(|i| i * 30 * DAY).collect();
        let start = t[4];
        t.extend((1..=5).map(|i| start + i * week));
        assert_eq!(usual_interval(&t), Some(week));
        assert_eq!(usual_interval(&[5]), None);
        assert_eq!(usual_interval(&[]), None);

        assert!(!is_due(0, week, 6 * DAY));
        assert!(is_due(0, week, 6 * DAY + DAY / 2));
        assert_eq!(describe_every(7), "ogni settimana");
        assert_eq!(describe_every(14), "ogni 2 settimane");
        assert_eq!(describe_every(30), "ogni mese");
        assert_eq!(describe_every(10), "ogni 10 giorni");
        assert_eq!(describe_ago(1), "ieri");
        assert_eq!(describe_ago(8), "8 giorni fa");
    }
}
