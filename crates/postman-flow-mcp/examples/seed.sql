-- Run once on a new SQLite database, outside the flow workspace.
CREATE TABLE accounts (id INTEGER PRIMARY KEY, name TEXT NOT NULL, state TEXT NOT NULL);
INSERT INTO accounts (id, name, state) VALUES (7, 'Ada', 'active');

CREATE TABLE inventory (sku TEXT PRIMARY KEY, quantity INTEGER NOT NULL CHECK (quantity >= 0));
