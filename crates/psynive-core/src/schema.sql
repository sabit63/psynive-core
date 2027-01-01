CREATE TABLE IF NOT EXISTS persona (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    seed_json TEXT NOT NULL,
    generation_id TEXT NOT NULL,
    state_version INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE TABLE IF NOT EXISTS persona_icon (
    id INTEGER PRIMARY KEY CHECK (id = 1) REFERENCES persona(id),
    png BLOB NOT NULL CHECK (length(png) BETWEEN 1 AND 98304)
) STRICT;

CREATE TABLE IF NOT EXISTS partner (
    partner_id TEXT PRIMARY KEY NOT NULL,
    scope_id BLOB NOT NULL UNIQUE
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS session (
    partner_id TEXT NOT NULL REFERENCES partner(partner_id),
    session_id TEXT NOT NULL,
    conversation_id BLOB NOT NULL UNIQUE,
    PRIMARY KEY (partner_id, session_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS recorded_input (
    input_id BLOB PRIMARY KEY NOT NULL,
    partner_id TEXT NOT NULL REFERENCES partner(partner_id),
    owner TEXT NOT NULL CHECK (owner IN ('partner', 'persona'))
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS forgotten_input (
    input_id BLOB PRIMARY KEY NOT NULL,
    memory_cleaned INTEGER NOT NULL DEFAULT 0 CHECK (memory_cleaned IN (0, 1))
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS forgotten_input_uncleaned
    ON forgotten_input(input_id) WHERE memory_cleaned = 0;

CREATE TABLE IF NOT EXISTS experience_trace (
    trace_id INTEGER PRIMARY KEY AUTOINCREMENT,
    partner_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    input_id BLOB NOT NULL UNIQUE,
    occurred_at INTEGER NOT NULL,
    weight REAL NOT NULL,
    reviewed_at INTEGER,
    FOREIGN KEY (partner_id, session_id) REFERENCES session(partner_id, session_id)
) STRICT;

CREATE INDEX IF NOT EXISTS trace_by_partner ON experience_trace(partner_id, occurred_at);
CREATE INDEX IF NOT EXISTS trace_by_session ON experience_trace(partner_id, session_id, occurred_at);
CREATE INDEX IF NOT EXISTS trace_unreviewed
    ON experience_trace(occurred_at, trace_id) WHERE reviewed_at IS NULL;
CREATE INDEX IF NOT EXISTS trace_unreviewed_by_partner
    ON experience_trace(partner_id, occurred_at, trace_id) WHERE reviewed_at IS NULL;

CREATE TABLE IF NOT EXISTS reflection_failure (
    partner_id TEXT PRIMARY KEY NOT NULL REFERENCES partner(partner_id),
    failures INTEGER NOT NULL CHECK (failures > 0)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS reflection_too_large (
    partner_id TEXT PRIMARY KEY NOT NULL REFERENCES partner(partner_id),
    required_bytes INTEGER NOT NULL CHECK (required_bytes > 0)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS reflection_input_rejected (
    partner_id TEXT PRIMARY KEY NOT NULL,
    session_id TEXT NOT NULL,
    http_status INTEGER NOT NULL CHECK (http_status IN (400, 413, 422)),
    model_id TEXT NOT NULL,
    input_limit_bytes INTEGER NOT NULL,
    marked_at INTEGER NOT NULL,
    FOREIGN KEY (partner_id, session_id) REFERENCES session(partner_id, session_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS belief (
    belief_id INTEGER PRIMARY KEY AUTOINCREMENT,
    statement TEXT NOT NULL,
    closed TEXT CHECK (closed IS NULL OR closed = 'archived'),
    is_seed INTEGER NOT NULL CHECK (is_seed IN (0, 1)),
    revisable INTEGER NOT NULL DEFAULT 0 CHECK (revisable IN (0, 1) AND (revisable = 0 OR is_seed = 1)),
    partner_id TEXT REFERENCES partner(partner_id),
    created_at INTEGER NOT NULL DEFAULT (CAST(round(unixepoch('subsec') * 1000) AS INTEGER))
) STRICT;

CREATE TABLE IF NOT EXISTS belief_replacement (
    belief_id INTEGER PRIMARY KEY REFERENCES belief(belief_id),
    replaces_id INTEGER NOT NULL REFERENCES belief(belief_id),
    CHECK (belief_id <> replaces_id)
) STRICT;
CREATE INDEX IF NOT EXISTS belief_replacement_by_replaces ON belief_replacement(replaces_id);

CREATE TABLE IF NOT EXISTS belief_trace (
    belief_id INTEGER NOT NULL REFERENCES belief(belief_id),
    trace_id INTEGER NOT NULL REFERENCES experience_trace(trace_id),
    origin INTEGER NOT NULL CHECK (origin IN (0, 1)),
    stance TEXT NOT NULL CHECK (stance IN ('support', 'counter')),
    recalled INTEGER NOT NULL DEFAULT 0 CHECK (recalled IN (0, 1)),
    PRIMARY KEY (belief_id, trace_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS belief_trace_by_trace ON belief_trace(trace_id);

CREATE TABLE IF NOT EXISTS belief_trace_read_input (
    belief_id INTEGER NOT NULL,
    trace_id INTEGER NOT NULL,
    input_id BLOB NOT NULL,
    PRIMARY KEY (belief_id, trace_id, input_id),
    FOREIGN KEY (belief_id, trace_id) REFERENCES belief_trace(belief_id, trace_id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS belief_trace_read_input_by_input ON belief_trace_read_input(input_id);

CREATE TABLE IF NOT EXISTS value_trace (
    value_id TEXT NOT NULL,
    trace_id INTEGER NOT NULL REFERENCES experience_trace(trace_id),
    stance TEXT NOT NULL CHECK (stance IN ('support', 'counter')),
    PRIMARY KEY (value_id, trace_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS value_trace_by_trace ON value_trace(trace_id);

-- Remember detached evidence only until the last piece is reviewed or forgotten.
CREATE TABLE IF NOT EXISTS removed_piece_belief (
    trace_id INTEGER NOT NULL REFERENCES experience_trace(trace_id) ON DELETE CASCADE,
    belief_id INTEGER NOT NULL REFERENCES belief(belief_id) ON DELETE CASCADE,
    PRIMARY KEY (trace_id, belief_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS removed_piece_value (
    trace_id INTEGER NOT NULL REFERENCES experience_trace(trace_id) ON DELETE CASCADE,
    value_id TEXT NOT NULL,
    PRIMARY KEY (trace_id, value_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS value_read_input (
    value_id TEXT NOT NULL,
    trace_id INTEGER NOT NULL,
    input_id BLOB NOT NULL,
    PRIMARY KEY (value_id, trace_id, input_id),
    FOREIGN KEY (value_id, trace_id) REFERENCES value_trace(value_id, trace_id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS value_read_input_by_input ON value_read_input(input_id);

CREATE TABLE IF NOT EXISTS evolution_event (
    event_id INTEGER PRIMARY KEY,
    kind TEXT NOT NULL,
    proposal_id BLOB UNIQUE,
    state_version INTEGER NOT NULL UNIQUE,
    partner_id TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    reviewed_json TEXT,
    changes_json TEXT,
    forget_json TEXT,
    CHECK ((kind = 'proposal' AND proposal_id IS NOT NULL AND reviewed_json IS NOT NULL
            AND changes_json IS NOT NULL AND forget_json IS NULL)
        OR (kind = 'forget' AND proposal_id IS NULL AND reviewed_json IS NULL
            AND changes_json IS NULL AND forget_json IS NOT NULL))
) STRICT;

CREATE TABLE IF NOT EXISTS belief_source (
    source_id INTEGER PRIMARY KEY REFERENCES belief(belief_id),
    belief_id INTEGER NOT NULL REFERENCES belief(belief_id),
    CHECK (source_id <> belief_id)
) STRICT;
CREATE INDEX IF NOT EXISTS belief_source_by_belief ON belief_source(belief_id, source_id);
CREATE TABLE IF NOT EXISTS belief_exception (
    belief_id INTEGER PRIMARY KEY REFERENCES belief(belief_id),
    rule_id INTEGER NOT NULL REFERENCES belief(belief_id),
    CHECK (belief_id > rule_id)
) STRICT;
CREATE INDEX IF NOT EXISTS belief_exception_by_rule ON belief_exception(rule_id);
CREATE TABLE IF NOT EXISTS belief_read (
    belief_id INTEGER NOT NULL REFERENCES belief(belief_id),
    read_id INTEGER NOT NULL REFERENCES belief(belief_id),
    PRIMARY KEY (belief_id, read_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS belief_read_by_read ON belief_read(read_id, belief_id);
CREATE TABLE IF NOT EXISTS belief_read_input (
    belief_id INTEGER NOT NULL REFERENCES belief(belief_id),
    input_id BLOB NOT NULL,
    PRIMARY KEY (belief_id, input_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS belief_read_input_by_input ON belief_read_input(input_id);
CREATE TABLE IF NOT EXISTS learning_direction_override (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    mode TEXT NOT NULL CHECK (mode IN ('seed', 'override', 'cleared')),
    statement TEXT CHECK (
        (mode = 'override' AND statement IS NOT NULL)
        OR (mode IN ('seed', 'cleared') AND statement IS NULL)
    ),
    revision INTEGER NOT NULL CHECK (revision > 0),
    updated_at INTEGER NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS learning_direction_event (
    state_version INTEGER PRIMARY KEY,
    created_at INTEGER NOT NULL,
    action TEXT NOT NULL CHECK (action IN ('set', 'clear', 'reset')),
    revision INTEGER NOT NULL CHECK (revision > 0)
) STRICT;

CREATE TABLE IF NOT EXISTS consolidation_state (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    considered_json TEXT NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS consolidation_exception (
    rule_id INTEGER NOT NULL,
    partner_id TEXT NOT NULL,
    considered_json TEXT NOT NULL,
    PRIMARY KEY (rule_id, partner_id)
) STRICT, WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS consolidation_recognition (
    rule_id INTEGER NOT NULL REFERENCES belief(belief_id) ON DELETE CASCADE,
    belief_id INTEGER NOT NULL REFERENCES belief(belief_id) ON DELETE CASCADE,
    PRIMARY KEY (rule_id, belief_id),
    CHECK (belief_id > rule_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS consolidation_recognition_by_belief ON consolidation_recognition(belief_id);
CREATE TABLE IF NOT EXISTS consolidation_truncation (
    kind TEXT NOT NULL CHECK (kind IN ('merge', 'exception', 'recognition')),
    material_key TEXT NOT NULL,
    attempts INTEGER NOT NULL CHECK (attempts > 0),
    PRIMARY KEY (kind, material_key)
) STRICT, WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS consolidation_event (
    state_version INTEGER PRIMARY KEY,
    created_at INTEGER NOT NULL,
    changes_json TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS llm_usage (
    batch INTEGER NOT NULL DEFAULT 0 CHECK (batch IN (0, 1)),
    row_id INTEGER PRIMARY KEY AUTOINCREMENT,
    call_id BLOB NOT NULL UNIQUE CHECK (length(call_id) = 16),
    stage TEXT NOT NULL CHECK (stage IN ('reflection', 'consolidation')),
    partner_id TEXT,
    provider_id TEXT NOT NULL CHECK (length(provider_id) BETWEEN 1 AND 256
        AND instr(provider_id, char(0)) = 0),
    model_id TEXT NOT NULL CHECK (length(model_id) BETWEEN 1 AND 256
        AND instr(model_id, char(0)) = 0),
    started_at INTEGER NOT NULL CHECK (started_at >= 0),
    duration_ms INTEGER NOT NULL CHECK (duration_ms >= 0),
    result TEXT NOT NULL CHECK (result IN ('completed', 'failed')),
    failure_reason TEXT CHECK (failure_reason IS NULL OR (length(failure_reason) BETWEEN 1 AND 64
        AND instr(failure_reason, char(0)) = 0)),
    outcome TEXT NOT NULL CHECK (outcome IN ('applied', 'no_proposal', 'rejected', 'invalid', 'failed')),
    input_tokens INTEGER CHECK (input_tokens >= 0),
    output_tokens INTEGER CHECK (output_tokens >= 0),
    cached_input_tokens INTEGER CHECK (cached_input_tokens >= 0),
    reasoning_output_tokens INTEGER CHECK (reasoning_output_tokens >= 0),
    CHECK ((result = 'failed') = (failure_reason IS NOT NULL))
) STRICT;
CREATE INDEX IF NOT EXISTS llm_usage_by_started_at ON llm_usage(started_at);

CREATE TABLE IF NOT EXISTS reflection_probe (
    call_id INTEGER PRIMARY KEY REFERENCES llm_usage(row_id),
    original_call_id INTEGER NOT NULL UNIQUE REFERENCES llm_usage(row_id),
    original_status INTEGER NOT NULL CHECK (original_status IN (400, 413, 422))
) STRICT;

CREATE TABLE IF NOT EXISTS admin_event (
    state_version INTEGER PRIMARY KEY,
    created_at INTEGER NOT NULL,
    change_json TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS learning_lease (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    kind TEXT NOT NULL CHECK (kind IN ('reflection', 'consolidation')),
    token TEXT NOT NULL,
    partner_id TEXT,
    session_id TEXT,
    acquired_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS vector_lease (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    token TEXT NOT NULL,
    partner_id TEXT NOT NULL,
    acquired_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
) STRICT;
