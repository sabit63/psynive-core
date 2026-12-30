CREATE TABLE IF NOT EXISTS shared_material (
    name TEXT PRIMARY KEY NOT NULL,
    scope_id BLOB NOT NULL UNIQUE
) STRICT, WITHOUT ROWID;

-- Input IDs outlive both the originals and their recorded_input rows.
CREATE TABLE IF NOT EXISTS shared_turn (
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

CREATE INDEX IF NOT EXISTS shared_turn_by_completion ON shared_turn(partner_id, completed_at, turn_id)
    WHERE text_state = 'present';
CREATE INDEX IF NOT EXISTS shared_turn_releasing ON shared_turn(partner_id) WHERE text_state = 'releasing';

CREATE VIEW IF NOT EXISTS shared_text_trace AS
    SELECT t.* FROM shared_turn s JOIN experience_trace t ON t.input_id = s.utterance_id
    WHERE s.text_state = 'present';

CREATE TABLE IF NOT EXISTS shared_turn_directory (
    utterance_id BLOB PRIMARY KEY
        REFERENCES shared_turn(utterance_id),
    directory_key BLOB NOT NULL
        CHECK (length(directory_key) = 32)
) STRICT, WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS shared_turn_directory_by_key
    ON shared_turn_directory(directory_key, utterance_id);
