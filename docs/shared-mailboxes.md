# Shared mailboxes

A shared mailbox is one address that several people read, and optionally answer from, such as
`support@example.com` or `info@example.com`. Each member sees it in Mail below their own
folders and keeps their own login, settings and search.

Shared mailboxes need the mail server that comes with Rave (the Docker stack, the all-in-one
image or the Debian / Proxmox LXC install). With an external IMAP server the section is not
shown and the API answers `SHARED_MAILBOX_UNAVAILABLE`.

## Creating one

Administration → Users → **Shared mailboxes** → **New shared mailbox**. Give it:

- **Address**: the login of the mailbox on the mail server (`support@example.com`). It gets a
  random password nobody sees; it cannot sign in to Rave, IMAP or SMTP by itself and is not
  listed among the users.
- **Name**: what members see in the folder list (*Support*).

Mail for the address is delivered to it like to any user, so the address must be one the mail
server accepts (the same domain as the users).

## Members

Add members from the mailbox's card. At most 20 people per mailbox; there is no limit on the
number of mailboxes. Each member has one role:

| Role | What the member can do |
|---|---|
| **Read** | See every folder and message; marking mail read or unread is shared, so it changes for everyone |
| **Read and send** | Also move, delete, flag and file mail, make folders, and send as the mailbox's address |

Removing a member takes the mailbox away within seconds: Rave first stops letting them in, then
takes their rights on the mail server, and then deletes their copy of its messages (cache and
search index). Deleting a user, or the mailbox itself, does the same.

## In Mail

The mailbox shows as its own group in the folder tree, with its Inbox, Sent, Drafts, Trash,
Junk and Archive, and folders members make. Read-only members see it marked *Read only* and
get no menus or drag and drop there.

- **Answering**: a reply from a shared folder is sent as the shared address. In your own
  folders the shared address is not offered unless you pick it under *From*.
- **Sending**: mail sent as the shared address goes through the mailbox's own connected account
  (below), never through your login, and the copy lands in the mailbox's Sent folder. A member
  whose role changes to *Read* while mail waits in the outbox cannot send it any more.
- **Search** finds messages in the shared mailbox too. Every member has their own index.
- **Notifications** for new mail in the shared Inbox come as push notifications (like your own
  Inbox, within about 30 s); the unread badge counts only your own mail.
- Snooze, mute, follow-up reminders, filters, filter suggestions and *Empty trash
  automatically* apply only to your own mailbox. AI agents (MCP) and webhooks do not see shared
  mailboxes, and addresses in them are not suggested as your own contacts.
- **Unsubscribe** takes the shared address off a mailing list, so only members with *Read and
  send* can use it there.

## Connected accounts

A shared mailbox gets mail sent to its address. On its card under **Connected accounts** you can
also connect other accounts for it, the same way as under Settings → Accounts
([Accounts](other-accounts.md)): their mail is fetched into the shared mailbox, and an account
marked *Members send through it* is what members with *Read and send* send through. Without
one, members can read but not send. Only administrators connect, change or remove these
accounts.

## Activity

Each mailbox's card has an **Activity** list: who was added, changed or removed, and who sent
which message (the subject, never the text). Recipients see only the shared address; who sent
is not written into the message.

## Mail server details

Rave turns on Dovecot's `acl` plugin with a `shared/` namespace and sets the rights itself
(`doveadm acl`); see [What Rave uses from the mail server](mail-server.md#shared-mailboxes).
Rights are given per user, never to `anyone` or `authenticated`, and nobody gets the `admin`
right, so a member cannot share the mailbox further.
