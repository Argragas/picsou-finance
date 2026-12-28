-- V188: Trading 212 API key and secret (encrypted), one connection per family member.
--
-- revision changes with every key stored, so an import started with another key writes nothing.
-- history_status is the outcome of the last import of orders, dividends and cash movements,
-- null before the first one ends.

CREATE TABLE trading212_connection (
    member_id       BIGINT        PRIMARY KEY REFERENCES family_member(id) ON DELETE CASCADE,
    api_key         TEXT          NOT NULL,
    api_secret      TEXT          NOT NULL,
    revision        TEXT          NOT NULL,
    status          VARCHAR(20)   NOT NULL DEFAULT 'CONNECTED'
        CHECK (status IN ('CONNECTED', 'ERROR', 'REAUTH_REQUIRED')),
    history_status  VARCHAR(20)
        CHECK (history_status IN ('COMPLETE', 'FORBIDDEN', 'FAILED')),
    last_synced_at  TIMESTAMPTZ,
    created_at      TIMESTAMPTZ   NOT NULL DEFAULT NOW(),
    updated_at      TIMESTAMPTZ   NOT NULL DEFAULT NOW()
);
