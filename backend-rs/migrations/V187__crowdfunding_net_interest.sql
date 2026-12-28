-- An instalment's interest net of tax, as the platform gives it (Bienprêter); NULL for a platform that
-- gives the gross amount only. SQLite counterpart: backend-rs/src/db/sqlite/migrations/V34__crowdfunding_net_interest.sql.
ALTER TABLE crowdfunding_instalment ADD COLUMN net_interest_eur NUMERIC(20, 8);
