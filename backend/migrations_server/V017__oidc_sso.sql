-- Generic OpenID Connect SSO: provider configurations managed in the web UI
-- and links from an OIDC subject to an existing Rave account. Linking happens
-- only from an authenticated session; a login never creates a row here.
CREATE TABLE IF NOT EXISTS oidc_providers (
    id                   TEXT PRIMARY KEY,
    display_name         TEXT NOT NULL,
    issuer               TEXT NOT NULL,
    client_id            TEXT NOT NULL,
    client_secret_sealed BLOB,
    redirect_uri         TEXT NOT NULL,
    scopes               TEXT NOT NULL,
    enabled              INTEGER NOT NULL DEFAULT 1,
    created_at           INTEGER NOT NULL,
    updated_at           INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS oidc_links (
    provider_id      TEXT NOT NULL,
    issuer           TEXT NOT NULL,
    subject          TEXT NOT NULL,
    user_hash        TEXT NOT NULL,
    login            TEXT NOT NULL,
    email            TEXT,
    created_at       INTEGER NOT NULL,
    PRIMARY KEY (provider_id, issuer, subject),
    UNIQUE (user_hash, provider_id)
);
