-- PostgreSQL V187__crowdfunding_net_interest: an instalment's interest net of tax, as the platform
-- gives it (Bienprêter); NULL for a platform that gives the gross amount only.
ALTER TABLE crowdfunding_instalment ADD COLUMN net_interest_eur TEXT;
