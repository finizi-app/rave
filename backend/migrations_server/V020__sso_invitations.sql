-- One-time invitation links to onboard a user onto SSO. Only the SHA-256 of
-- the token is kept; the raw token exists in the email link, in the
-- administrator's create/resend response, and sealed in the OIDC state while
-- a flow started from the link is in progress.
CREATE TABLE sso_invitations (
    id                   TEXT PRIMARY KEY,
    token_sha256         TEXT NOT NULL UNIQUE,
    login                TEXT NOT NULL,
    created_by           TEXT NOT NULL,
    created_at           INTEGER NOT NULL,
    expires_at           INTEGER NOT NULL,
    last_sent_at         INTEGER,
    accepted_at          INTEGER,
    accepted_provider_id TEXT,
    accepted_subject     TEXT,
    revoked_at           INTEGER,
    -- The provider the administrator chose; only this one can complete it.
    provider_id          TEXT NOT NULL DEFAULT '',
    -- Inviting added this login to the directory (no account before).
    created_user         INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX sso_invitations_login ON sso_invitations (login);
