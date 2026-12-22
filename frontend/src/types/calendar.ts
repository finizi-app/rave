/** A calendar event returned by the API. */
export type CalendarEvent = {
  id: string;
  title: string;
  description: string;
  location: string;
  start_time: string;
  end_time: string;
  all_day: boolean;
  recurrence_rule: string | null;
  attendees: string;
  organizer: string;
  status: string;
  source: string;
  source_uid: string | null;
  meeting_url: string | null;
  color: string | null;
  reminder_minutes: number | null;
  created_at: string;
  updated_at: string;
  /** The series this is an occurrence of (Rave's master id, Google's recurringEventId). */
  series_id?: string;
  /** The occurrence's original start (Rave's own calendar; a CalDAV occurrence's key). */
  recurrence_id?: string;
  /** A meeting someone else organizes that guests may not change (Google, Outlook, CalDAV). */
  guest_copy?: boolean;
  /** Your answer to an invitation in an Outlook or CalDAV calendar (present when you can answer it there). */
  my_response?: "accepted" | "tentative" | "declined" | "needsAction";
  /**
   * The calendars it is shown from, as the calendar's quick list names them
   * (`rave`, `google:<account>:<calendar>`, `cal:<calendar>`): several when
   * the same meeting is in more than one calendar. Absent from older servers.
   */
  calendars?: string[];
  /** Which of Rave's own calendars it is in (absent for other calendars' events and older servers). */
  calendar_id?: number;
  /** Who last changed it, when that was someone else than its calendar's owner (a member of a shared calendar). */
  updated_by?: string;
  /** In a calendar another user shares with this one: whose, and what this user may do with it. */
  shared?: SharedEventInfo;
  /**
   * A meeting of Rave's own calendars the user organizes: its guests and
   * their answers as they came back by mail (single-event fetch only).
   */
  guests?: GuestAnswer[];
};

/**
 * A role on a shared calendar: `freebusy` sees only when the owner is busy,
 * `read` sees every event, `write` also adds and changes them.
 */
export type ShareRole = "freebusy" | "read" | "write";

/** What an event of a shared calendar says about its share (`CalendarEvent.shared`). */
export type SharedEventInfo = {
  share: string;
  /** The owner's login and name. */
  owner: string;
  owner_name: string;
  role: ShareRole;
  /** The user may change it. */
  can_edit: boolean;
  /** Times, guests and deleting are its organizer's: only the title, place and notes can change. */
  times_locked?: boolean;
  /** Who organizes it (a login), for an event with guests. */
  organizer?: string;
  /** The user made it: Rave mails its guests from the user's own account. */
  mails_guests?: boolean;
};

/** A calendar another user of this Rave shares with the user (`GET /calendar/calendars`). */
export type SharedCalendar = {
  share: string;
  owner_login: string;
  owner_name: string;
  /** The owner's name for it ('' for their unnamed default). */
  name: string;
  /** The colour the user sees it in (their own choice, else the calendar's). */
  color: string;
  /** The user's own colour for it, when they chose one. */
  member_color: string | null;
  role: ShareRole;
  /** The user's reminders for it: null as each event says, -1 off, n minutes before. */
  reminder: number | null;
  /** False while its owner is disabled or being deleted: no events show. */
  available: boolean;
};

/** A member of one of the user's own calendars, as its owner sees them. */
export type CalendarMember = {
  share: string;
  login: string;
  role: ShareRole;
  created_at: number;
  last_access_at: number | null;
};

/** One entry of a shared calendar's membership log. */
export type CalendarShareLogEntry = {
  at: number;
  actor: string;
  /** added, role_changed, removed, left, calendar_deleted, user_deleted */
  event: string;
  detail: string | null;
};

/** A guest of a meeting the user organizes and their answer (iCalendar PARTSTAT). */
export type GuestAnswer = {
  email: string;
  partstat: "NEEDS-ACTION" | "ACCEPTED" | "DECLINED" | "TENTATIVE" | "DELEGATED" | string;
};

/**
 * What became of the invitations a change sends (in the answer of a save
 * or delete when Rave mails the guests): `queued` in the outbox, `skipped`
 * (the user chose not to send), `refused` (`code` says why: a limit, the
 * demo, no sending address), `failed`, or `none` (nothing to tell).
 */
export type InvitationsOutcome = {
  status: "queued" | "skipped" | "refused" | "failed" | "none";
  guests: number;
  method: "REQUEST" | "CANCEL" | "REPLY" | null;
  from: string | null;
  code: string | null;
};

/** Who tells a calendar's guests (`GET /calendar/scheduling`). */
export type SchedulingInfo = {
  /** `rave`: Rave mails them; `server`: the CalDAV server does; `unknown`: could not ask. */
  by: "rave" | "server" | "unknown";
  /** The address invitations go out from. */
  from: { identity_id: number | null; email: string; name: string } | null;
  /** The public demo: nothing is mailed. */
  demo: boolean;
  limits: { per_hour: number; per_day: number; guests: number };
};

/**
 * Invitations from a phone that waited for a sign-in (`POST
 * /calendar/scheduling/held`), in guests: still `waiting` (a sending limit),
 * `sent` or `expired` within the last hour, and when the latest of those was.
 */
export type HeldInvitations = { waiting: number; sent: number; expired: number; at: number };

/** One of the user's own calendars in Rave (`GET /calendar/calendars`). */
export type OwnCalendar = {
  id: number;
  uid: string;
  /** Empty for the default calendar until it is named: the app shows its own word for it. */
  name: string;
  /** A palette name (EVENT_COLORS). */
  color: string;
  /** Where new events go; it cannot be deleted. */
  default: boolean;
  position: number;
  /** Events in it (a repeating event counts once). */
  events: number;
  members: number;
  /** The identity its meetings' invitations go out as; null: the default address. */
  organizer_identity_id?: number | null;
};

export type CalendarsResponse = {
  own: OwnCalendar[];
  /** Calendars other users of this Rave share with this one. */
  shared_with_me: SharedCalendar[];
};

/** Which occurrences of a repeating event a change or deletion applies to. */
export type RecurrenceScope = "this" | "following" | "all";

/** Body for POST /events. */
export type CreateEventRequest = {
  /** Create in this Google calendar instead of Rav's own. */
  google?: { account_id: number; calendar_id: string };
  /** Or in this CalDAV calendar (its id among the account's calendars). */
  caldav?: number;
  /** Or in this Outlook / Microsoft 365 calendar. */
  graph?: number;
  /** Or in this one of Rave's own calendars (the default when none of these is given). */
  calendar?: number;
  /** Or in this calendar shared with the user (a share id; the `write` role). */
  shared?: string;
  /** IANA zone of local times (for Google). */
  time_zone?: string;
  title: string;
  description?: string;
  location?: string;
  start_time: string;
  end_time: string;
  all_day?: boolean;
  meeting_url?: string;
  color?: string;
  reminder_minutes?: number;
  attendees?: string;
  /** RFC 5545 RRULE value (FREQ=...); absent: does not repeat. */
  recurrence_rule?: string;
  /** Don't mail the guests (Rave's and CalDAV calendars Rave schedules for; Google: asked not to). */
  quiet?: boolean;
};

/** Body for PATCH /events/:id. */
export type UpdateEventRequest = {
  time_zone?: string;
  title?: string;
  description?: string;
  location?: string;
  start_time?: string;
  end_time?: string;
  all_day?: boolean;
  meeting_url?: string;
  color?: string;
  reminder_minutes?: number;
  status?: string;
  attendees?: string;
  /** The repeat rule; "" ends the repetition. */
  recurrence_rule?: string;
  /** Moves an event of Rave's own calendars to this one of them (a repeating event whole). */
  calendar_id?: number;
};

/** User calendar preferences. */
export type CalendarSettings = {
  default_view: string;
  week_starts_on: number;
  show_week_numbers?: boolean;
  working_hours_start: string;
  working_hours_end: string;
  time_format: string;
  zoom_link: string;
  teams_link: string;
  meet_link: string;
  caldav_url: string;
  caldav_username: string;
  caldav_enabled: boolean;
};

/** A meeting link template. */
export type MeetingTemplate = {
  id: number;
  name: string;
  url_template: string;
  icon: string;
  is_default: boolean;
};

/** Response from GET /events. */
export type CalendarEventsResponse = {
  events: CalendarEvent[];
};

/** Response from GET /meeting-templates. */
export type MeetingTemplatesResponse = {
  templates: MeetingTemplate[];
};
