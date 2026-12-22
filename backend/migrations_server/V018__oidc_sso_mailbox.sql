-- Mailbox sign-in through the bundled Dovecot: store the sealed provider
-- refresh token on a link, and let administrators explicitly trust a provider
-- for the administrator two-step requirement (off by default).
ALTER TABLE oidc_links ADD COLUMN refresh_sealed BLOB;

ALTER TABLE oidc_providers ADD COLUMN trusted_admin_two_step INTEGER NOT NULL DEFAULT 0;
