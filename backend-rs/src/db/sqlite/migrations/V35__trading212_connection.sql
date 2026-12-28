-- PostgreSQL V188__trading212_connection: Trading 212 API key and secret, one per family member.
CREATE TABLE trading212_connection (
    member_id INTEGER PRIMARY KEY REFERENCES family_member(id) ON DELETE CASCADE,
    api_key TEXT NOT NULL,
    api_secret TEXT NOT NULL,
    revision TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'CONNECTED' CHECK (status IN ('CONNECTED', 'ERROR', 'REAUTH_REQUIRED')),
    history_status TEXT CHECK (history_status IN ('COMPLETE', 'FORBIDDEN', 'FAILED')),
    last_synced_at TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f000Z', 'now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f000Z', 'now'))
);
