DROP TABLE IF EXISTS spesa;

CREATE TABLE spesa (
	id INTEGER PRIMARY KEY AUTOINCREMENT,
	name TEXT UNIQUE NOT NULL,
	quantity INT NOT NULL,
	category INT NOT NULL,
	count INT NOT NULL,
	toTake BOOLEAN NOT NULL
);

-- Area of each product (src/areas.rs): the ids change, so it is dropped too; the
-- server creates it again at startup. Areas and shops are kept.
DROP TABLE IF EXISTS product_areas;

DROP TABLE IF EXISTS history;

CREATE TABLE history (
	id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT UNIQUE,
	spesa_id INTEGER NOT NULL,
	taken_at INTEGER
);

-- Suggestions dismissed with "non ora", until the given time (Unix seconds).
DROP TABLE IF EXISTS postponed;
CREATE TABLE postponed (
	spesa_id INTEGER PRIMARY KEY,
	until INTEGER NOT NULL
);

-- "Accantonati": products on the list kept out of the current shopping; they come
-- back when it is over (the last other product taken).
DROP TABLE IF EXISTS on_hold;
CREATE TABLE on_hold (
	spesa_id INTEGER PRIMARY KEY,
	since INTEGER NOT NULL
);

-- Shoppings closed (the list of the current shopping emptied): "Spesa finita...".
DROP TABLE IF EXISTS shopping_sessions;
CREATE TABLE shopping_sessions (
	id INTEGER PRIMARY KEY AUTOINCREMENT,
	closed_at INTEGER NOT NULL
);

-- Log of the list: products put on it, taken, taken off (kept for a month).
DROP TABLE IF EXISTS log;
CREATE TABLE log (
	id INTEGER PRIMARY KEY AUTOINCREMENT,
	at INTEGER NOT NULL,
	product TEXT NOT NULL,
	action TEXT NOT NULL,
	source TEXT NOT NULL
);
CREATE INDEX log_at ON log (at);

-- Time (Unix seconds) at which the product was taken, also when the row
-- is inserted by programs that do not set it (e.g. the old Python app).
CREATE TRIGGER history_taken_at AFTER INSERT ON history
WHEN NEW.taken_at IS NULL
BEGIN
	UPDATE history SET taken_at = CAST(strftime('%s', 'now') AS INTEGER) WHERE id = NEW.id;
END;
