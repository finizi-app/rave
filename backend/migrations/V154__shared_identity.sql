-- Shared mailboxes (`crate::shared_mailbox`): the identity Rave keeps for a
-- member who may send as a shared mailbox. Set: the mailbox's id in the
-- server database; the row is written and removed by the server on
-- membership changes, and a send through it is authorised against the
-- server database at send time (the row is never proof of the right).
ALTER TABLE identities ADD COLUMN shared_mailbox_id INTEGER;
