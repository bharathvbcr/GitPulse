-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
-- SPDX-License-Identifier: MIT OR Apache-2.0

-- For tests that write unresolved calls or dead symbols by hand. Like
-- `edge_rows` (devmap_edge_rows.sql), these are views in the current store
-- schema: `unresolved_texts` and `unresolved_rows` since 47,
-- `generation_dead_symbols` since 48. The triggers are temporary, so the store
-- a test builds holds nothing a real one does not. A view takes no
-- `ON CONFLICT`; a text that is already there is kept.
CREATE TEMP TRIGGER IF NOT EXISTS test_unresolved_texts_insert
INSTEAD OF INSERT ON main.unresolved_texts
BEGIN
    INSERT OR IGNORE INTO ledger_text_shapes (head, mid, tail) VALUES (NEW.text, '', '');
    INSERT OR IGNORE INTO ledger_texts (id, shape_id, symbol_id, file_id)
    SELECT NEW.id, id, 0, 0 FROM ledger_text_shapes
     WHERE head = NEW.text AND mid = '' AND tail = '';
END;

CREATE TEMP TRIGGER IF NOT EXISTS test_unresolved_rows_insert
INSTEAD OF INSERT ON main.unresolved_rows
BEGIN
    INSERT OR IGNORE INTO symbol_texts (text)
    VALUES (NEW.source_symbol), (NEW.callee_name);
    INSERT OR IGNORE INTO symbol_texts (text)
    SELECT NEW.receiver WHERE NEW.receiver IS NOT NULL;
    INSERT INTO ledger_rows
        (unresolved_id, source_file_id, source_id, callee_id, reason_id,
         classification_id, receiver_id, valid_from, valid_to)
    VALUES
        (NEW.unresolved_id, NEW.source_file_id,
         (SELECT id FROM symbol_texts WHERE text = NEW.source_symbol),
         (SELECT id FROM symbol_texts WHERE text = NEW.callee_name),
         NEW.reason_id, NEW.classification_id,
         (SELECT id FROM symbol_texts WHERE text = NEW.receiver),
         NEW.valid_from, NEW.valid_to);
END;

CREATE TEMP TRIGGER IF NOT EXISTS test_dead_symbols_insert
INSTEAD OF INSERT ON main.generation_dead_symbols
BEGIN
    INSERT OR IGNORE INTO dead_lists (generation_id, list_id)
    VALUES (NEW.generation_id, NEW.generation_id);
    INSERT OR IGNORE INTO dead_labels (text)
    SELECT NEW.exemption_reason WHERE NEW.exemption_reason IS NOT NULL
    UNION SELECT NEW.evidence_path WHERE NEW.evidence_path IS NOT NULL
    UNION SELECT NEW.test_reachability WHERE NEW.test_reachability IS NOT NULL;
    INSERT INTO dead_reports
        (list_id, ordinal, file_id, symbol_name, confidence, is_exempt,
         exemption_reason_id, evidence_sites, evidence_path_id, evidence_byte,
         test_reachability_id, test_caller_count)
    VALUES
        ((SELECT list_id FROM dead_lists WHERE generation_id = NEW.generation_id),
         NEW.ordinal, (SELECT id FROM paths WHERE path = NEW.file_path),
         NEW.symbol_name, NEW.confidence, NEW.is_exempt,
         (SELECT id FROM dead_labels WHERE text = NEW.exemption_reason),
         NEW.evidence_sites,
         (SELECT id FROM dead_labels WHERE text = NEW.evidence_path),
         NEW.evidence_byte,
         (SELECT id FROM dead_labels WHERE text = NEW.test_reachability),
         NEW.test_caller_count);
END;
