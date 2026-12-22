-- SSO-only sign-in policy.
--
-- `last_login_at` on a link proves that the linked identity has actually
-- completed an OIDC sign-in. Linking alone does not set it, so an
-- administrator cannot enable SSO-only before a successful SSO login.
ALTER TABLE oidc_links ADD COLUMN last_login_at INTEGER;

-- Server-wide authentication policy (one row, id = 1). The stored setting
-- can be bypassed with DISABLE_SSO_ONLY, which never changes this row.
CREATE TABLE auth_settings (
    id         INTEGER PRIMARY KEY CHECK (id = 1),
    sso_only   INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL DEFAULT 0,
    updated_by TEXT
);

INSERT OR IGNORE INTO auth_settings (id, sso_only, updated_at, updated_by) VALUES (1, 0, 0, NULL);
