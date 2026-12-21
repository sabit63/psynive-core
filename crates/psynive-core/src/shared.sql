CREATE TABLE shared_material (
    name TEXT PRIMARY KEY NOT NULL,
    scope_id BLOB NOT NULL UNIQUE
) STRICT, WITHOUT ROWID;

-- Input IDs outlive both the originals and their recorded_input rows.
CREATE TABLE shared_turn (
    turn_id INTEGER PRIMARY KEY,
    partner_id TEXT NOT NULL REFERENCES partner(partner_id),
    utterance_id BLOB NOT NULL UNIQUE,
    reply_id BLOB NOT NULL UNIQUE,
    utterance_key TEXT NOT NULL,
    reply_key TEXT NOT NULL,
    completed_at INTEGER NOT NULL,
    context_supplied INTEGER NOT NULL CHECK (context_supplied IN (0, 1)),
    read_bytes INTEGER NOT NULL DEFAULT 0 CHECK (read_bytes >= 0),
    text_state TEXT NOT NULL DEFAULT 'present' CHECK (text_state IN ('present', 'releasing', 'released')),
    UNIQUE (partner_id, utterance_key),
    UNIQUE (partner_id, reply_key),
    CHECK (utterance_key <> reply_key)
) STRICT;

CREATE INDEX shared_turn_by_completion ON shared_turn(partner_id, completed_at, turn_id)
    WHERE text_state = 'present';
CREATE INDEX shared_turn_releasing ON shared_turn(partner_id) WHERE text_state = 'releasing';

CREATE VIEW shared_text_trace AS
    SELECT t.* FROM shared_turn s JOIN experience_trace t ON t.input_id = s.utterance_id
    WHERE s.text_state = 'present';
