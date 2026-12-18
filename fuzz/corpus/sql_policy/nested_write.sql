WITH changed AS (DELETE FROM Items WHERE id = 1 RETURNING id) SELECT id FROM changed
