-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
-- SPDX-License-Identifier: MIT OR Apache-2.0

-- For tests that write DevMap edges by hand. Since store schema 47 `edge_rows`
-- is a view: an edge names its symbols by id. This lets one connection insert
-- into it as before. It is temporary, so the store a test builds holds nothing
-- a real one does not.
CREATE TEMP TRIGGER IF NOT EXISTS test_edge_rows_insert
INSTEAD OF INSERT ON main.edge_rows
BEGIN
    INSERT OR IGNORE INTO symbol_texts (text)
    VALUES (NEW.source_symbol), (NEW.target_symbol);
    INSERT INTO edge_facts
        (edge_id, source_file_id, target_file_id, source_id, target_id,
         edge_kind, confidence, resolution, candidate_total, valid_from, valid_to)
    VALUES
        (NEW.edge_id, NEW.source_file_id, NEW.target_file_id,
         (SELECT id FROM symbol_texts WHERE text = NEW.source_symbol),
         (SELECT id FROM symbol_texts WHERE text = NEW.target_symbol),
         NEW.edge_kind, NEW.confidence, NEW.resolution, NEW.candidate_total,
         NEW.valid_from, NEW.valid_to);
END;
