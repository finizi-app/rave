-- Where a mailbox is signed in (V061), plus which b4b-api session a sign-in
-- came from. `sid` is that b4b session for a one-click SSO sign-in, NULL for
-- a direct password sign-in: signing out (or revoking) the b4b session
-- signs out this one too, which Iris asks for through
-- POST /internal/sessions/revoke (routes/internal.rs).
ALTER TABLE sessions ADD COLUMN sid TEXT;
CREATE INDEX IF NOT EXISTS idx_sessions_sid ON sessions(sid);

-- Every row predates the column, so none says which b4b session it came
-- from, and the sessions they describe are indistinguishable on disk (an
-- SSO one and a password one look the same in SESSION_PERSIST). They all
-- end here: their session files are deleted on the same upgrade, and every
-- sign-in records a fresh row.
DELETE FROM sessions;
