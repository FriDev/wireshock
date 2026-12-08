//! Shared API contract between the WireShock web app (`apps/web`) and the
//! API worker (`apps/api`). Everything here is plain serde data and compiles
//! on both `wasm32-unknown-unknown` and native targets.
//!
//! Conventions:
//! * All timestamps are Unix epoch **milliseconds** (`i64`).
//! * All JSON uses `snake_case` field names; enums are tagged with `"type"`
//!   (or are plain lowercase strings when they carry no data).
//! * Ids: accounts use opaque string ids (`acc_<ulid>`), folders and messages
//!   use tenant-local integer ids (`i64`) assigned by the tenant store.
//! * Every mutating request coming from the client carries a `client_op_id`
//!   (random string generated client side) so the offline outbox can replay
//!   requests safely: the server must treat a repeated `client_op_id` as a
//!   no-op that returns the original result.

use serde::{Deserialize, Serialize};

pub type AccountId = String;
pub type FolderId = i64;
pub type MessageId = i64;
pub type UnixMs = i64;

// ---------------------------------------------------------------------------
// Auth / user
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct User {
    pub id: String,
    pub email: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
    pub created_at: UnixMs,
    /// Instance administrator (self-hosted; the first registered user).
    #[serde(default)]
    pub is_admin: bool,
    #[serde(default)]
    pub plan: Plan,
}

/// Subscription plan. Limits per plan come from server configuration.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "lowercase")]
pub enum Plan {
    #[default]
    Free,
    /// Reserved for the paid hosted plan.
    Pro,
}

/// Limits of a plan. Exceeding one yields `ApiError{code:"limit_reached"}` (403).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlanLimits {
    /// Connected mail accounts.
    pub max_accounts: u32,
    /// Message body cache per user (least recently opened bodies are evicted).
    pub cache_bytes: u64,
    /// Sync cadence while no client is connected.
    pub background_sync_secs: u32,
    /// Maximum size of one outgoing message (incl. attachments, before encoding).
    pub max_send_bytes: u64,
}

/// `GET /api/me/usage`
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Usage {
    pub plan: Plan,
    pub limits: PlanLimits,
    pub accounts: u32,
    pub cache_bytes: u64,
}

/// `GET /api/auth/session`
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionInfo {
    pub user: Option<User>,
    /// Which sign-in methods the server currently has configured.
    pub methods: AuthMethods,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AuthMethods {
    pub passkey: bool,
    pub magic_link: bool,
    pub google: bool,
}

/// `POST /api/auth/magic-link` — sends a sign-in link to the address.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MagicLinkRequest {
    pub email: String,
    /// Invite code for new users when `ServerInfo.signups == "invite"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite_code: Option<String>,
}

/// `POST /api/auth/email-code/verify` — sign in with the 6-digit code from
/// the sign-in email (same email as the magic link; 15-minute expiry, 10
/// attempts). Responds with `SessionInfo` and sets the session cookie.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EmailCodeVerify {
    pub email: String,
    pub code: String,
}

/// `POST /api/auth/passkey/register/options` (signed in, adds a passkey) or
/// `POST /api/auth/passkey/signup/options` (new user, body carries email).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PasskeySignupRequest {
    pub email: String,
    pub name: Option<String>,
    /// Invite code for new users when `ServerInfo.signups == "invite"`
    /// (ignored by `register/options`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite_code: Option<String>,
}

/// Opaque WebAuthn JSON (PublicKeyCredentialCreationOptionsJSON /
/// PublicKeyCredentialRequestOptionsJSON as in WebAuthn L3), plus a
/// server-issued `challenge_id` to send back with the response.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PasskeyOptions {
    pub challenge_id: String,
    pub public_key: serde_json::Value,
}

/// Response for `.../finish` endpoints. `credential` is the
/// RegistrationResponseJSON / AuthenticationResponseJSON (base64url fields).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PasskeyFinish {
    pub challenge_id: String,
    pub credential: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PasskeyInfo {
    pub id: String,
    pub name: String,
    pub created_at: UnixMs,
    pub last_used_at: Option<UnixMs>,
}

// ---------------------------------------------------------------------------
// Accounts
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    Imap,
    Pop3,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Security {
    /// Implicit TLS (IMAPS 993, POP3S 995, SMTPS 465).
    Tls,
    /// Plain connection upgraded with STARTTLS / STLS (143, 110, 587).
    Starttls,
    /// No encryption. Only allowed when the user explicitly opts in.
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub security: Security,
}

/// Well-known providers get presets, icons and tailored onboarding.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Gmail,
    Outlook,
    Yahoo,
    Icloud,
    Fastmail,
    Zoho,
    Aol,
    Gmx,
    Proton,
    Other,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AuthKind {
    Password,
    GmailOauth,
    MicrosoftOauth,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum NotifyMode {
    /// Notify for every new message in the inbox.
    #[default]
    All,
    /// Smart: only messages categorised as `people` (Spark-style).
    People,
    Off,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AccountStatus {
    Ok,
    Syncing,
    /// Credentials rejected / token revoked: user must re-authenticate.
    AuthError { message: String },
    /// Transient or configuration error (DNS, TLS, timeouts…).
    Error { message: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Account {
    pub id: AccountId,
    pub email: String,
    pub display_name: String,
    /// `#rrggbb` accent used for the account dot / unified inbox marker.
    pub color: String,
    pub provider: Provider,
    pub protocol: Protocol,
    pub auth_kind: AuthKind,
    pub incoming: ServerConfig,
    pub outgoing: ServerConfig,
    pub username: String,
    pub status: AccountStatus,
    pub notify: NotifyMode,
    pub signature: Option<String>,
    /// Keep this account's signature in sync with the mail provider when
    /// supported (e.g. Gmail SendAs API).
    #[serde(default)]
    pub signature_sync: bool,
    /// Origin of the stored signature (`"gmail_api"`, `"sent_mail"`, `"manual"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_source: Option<String>,
    pub sort_order: i32,
    pub last_sync_at: Option<UnixMs>,
    pub created_at: UnixMs,
}

impl Account {
    /// True when the provider exposes a native API to sync signatures
    /// (currently Gmail OAuth via Gmail `users.settings.sendAs`).
    pub fn supports_provider_signature_sync(&self) -> bool {
        self.auth_kind == AuthKind::GmailOauth
    }
}

/// Credentials as entered by the user. Never returned by the API except in
/// the explicit export endpoint.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AccountCredentials {
    Password {
        password: String,
    },
    /// Bring-your-own Google OAuth client. `refresh_token` is absent while the
    /// OAuth consent is pending and set after the callback succeeds.
    GmailOauth {
        client_id: String,
        client_secret: String,
        refresh_token: Option<String>,
    },
    /// Bring-your-own Microsoft Entra (Azure AD) app registration.
    /// `tenant` is usually "common" (personal + work) or "consumers".
    /// `client_secret` is required (Entra app registered with the Web platform).
    MicrosoftOauth {
        client_id: String,
        tenant: String,
        client_secret: Option<String>,
        refresh_token: Option<String>,
    },
}

/// `POST /api/accounts` (also used by `POST /api/accounts/test` which only
/// verifies connectivity + login and returns `TestAccountResult`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NewAccount {
    pub email: String,
    pub display_name: String,
    pub color: Option<String>,
    pub provider: Provider,
    pub protocol: Protocol,
    pub incoming: ServerConfig,
    pub outgoing: ServerConfig,
    pub username: String,
    pub credentials: AccountCredentials,
    pub notify: Option<NotifyMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_sync: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TestAccountResult {
    pub incoming_ok: bool,
    pub outgoing_ok: bool,
    pub incoming_error: Option<String>,
    pub outgoing_error: Option<String>,
}

/// Response of `POST /api/accounts` for Gmail OAuth accounts: the browser
/// must navigate to `authorize_url`; Google redirects back to
/// `/api/oauth/gmail/callback` which finishes setup and redirects to
/// `/#/accounts/<id>?connected=1`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CreateAccountResponse {
    pub account: Account,
    pub authorize_url: Option<String>,
}

/// Public summary of a user's saved bring-your-own OAuth client (secret stays on the server).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SavedOauthClient {
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<String>,
}

/// `GET /api/accounts/oauth-clients` — saved OAuth clients available for reuse across accounts.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SavedOauthClients {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gmail: Option<SavedOauthClient>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub microsoft: Option<SavedOauthClient>,
}

mod double_option {
    use serde::{Deserialize, Deserializer};
    pub fn deserialize<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
    where
        T: Deserialize<'de>,
        D: Deserializer<'de>,
    {
        Deserialize::deserialize(deserializer).map(Some)
    }
}

/// `PATCH /api/accounts/:id` — all fields optional.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct UpdateAccount {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify: Option<NotifyMode>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "double_option::deserialize")]
    pub signature: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_sync: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort_order: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incoming: Option<ServerConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outgoing: Option<ServerConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credentials: Option<AccountCredentials>,
}

/// `GET /api/autoconfig?email=` — best-effort server settings discovery
/// (built-in presets, then Mozilla ISPDB, then MX-based guesses).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AutoConfig {
    pub provider: Provider,
    pub imap: Option<ServerConfig>,
    pub pop3: Option<ServerConfig>,
    pub smtp: Option<ServerConfig>,
    /// Username template result, usually the full email address.
    pub username: String,
    /// Provider-specific hint shown in onboarding, e.g. "Use an app password".
    pub note: Option<String>,
    pub oauth_available: bool,
}

/// One-click backup: `GET /api/accounts/export` returns this (credentials in
/// clear, over TLS, session required). The client encrypts it with a
/// passphrase (PBKDF2-SHA256 600k + AES-256-GCM via WebCrypto) and downloads
/// a `.wireshock` file. `POST /api/accounts/import` accepts the decrypted
/// payload and returns the created accounts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AccountsExport {
    pub version: u32,
    pub exported_at: UnixMs,
    pub accounts: Vec<NewAccount>,
}

/// `GET /api/info` — server identity and signup policy (no auth), served by
/// both the hosted and the self-hosted backend.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ServerInfo {
    pub name: String,    // "WireShock"
    pub version: String,
    /// "open" (anyone can sign up), "invite" (admin-issued invites), "closed".
    pub signups: String,
    /// Optional instance branding/name set by the operator.
    pub instance_name: Option<String>,
    /// Base URL the server believes it is served from (used for OAuth redirect hints).
    pub public_url: String,
    pub push: bool,
    #[serde(default)]
    pub open_tracking_available: bool,
    #[serde(default)]
    pub standalone_admin: bool,
    /// An empty self-hosted instance still needs its first administrator.
    #[serde(default)]
    pub setup_required: bool,
    #[serde(default)]
    pub setup_code_required: bool,
}

// ---------------------------------------------------------------------------
// Instance administration (`/api/admin/*`)
// ---------------------------------------------------------------------------

/// Signups in `invite` mode need a code: send it as an extra `"invite"`
/// field in the JSON body of `POST /api/auth/passkey/signup/options` and
/// `POST /api/auth/magic-link`, or as `?invite=` on `GET /api/auth/google/start`.
/// `GET /api/admin/invites` → `Vec<Invite>`, `POST /api/admin/invites`
/// (`NewInvite`) → `Invite`, `DELETE /api/admin/invites/:code`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Invite {
    pub code: String,
    /// Ready-to-share link: `<public_url>/#/signup?invite=<code>`.
    pub url: String,
    pub note: Option<String>,
    /// Restrict the invite to this email address (optional).
    pub email: Option<String>,
    pub created_at: UnixMs,
    pub expires_at: Option<UnixMs>,
    pub used_at: Option<UnixMs>,
    pub used_by: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct NewInvite {
    pub note: Option<String>,
    pub email: Option<String>,
    /// Defaults to 7 days; 0 = never expires.
    pub expires_in_days: Option<u32>,
}

/// `GET /api/admin/users`
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AdminUser {
    pub id: String,
    pub email: String,
    pub name: Option<String>,
    pub is_admin: bool,
    pub created_at: UnixMs,
    pub last_seen_at: Option<UnixMs>,
    pub passkeys: u32,
    #[serde(default)]
    pub plan: Plan,
    #[serde(default)]
    pub paid_accounts: u32,
    #[serde(default)]
    pub email_verified: bool,
}

/// `PATCH /api/admin/users/:id` — all fields optional.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct UpdateUser {
    pub plan: Option<Plan>,
}

/// File format of the encrypted backup (`.wireshock`, JSON).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EncryptedBackup {
    pub format: String, // "wireshock-backup"
    pub version: u32,   // 1
    pub kdf: String,    // "PBKDF2-SHA256"
    pub iterations: u32,
    pub salt: String,   // base64
    pub iv: String,     // base64, 12 bytes
    pub ciphertext: String, // base64 AES-256-GCM of JSON AccountsExport
}

// ---------------------------------------------------------------------------
// Folders & messages
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum FolderRole {
    Inbox,
    Sent,
    Drafts,
    Archive,
    Trash,
    Spam,
    /// Gmail "[Gmail]/All Mail".
    All,
    Other,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Folder {
    pub id: FolderId,
    pub account_id: AccountId,
    /// Full server path (IMAP mailbox name, decoded from modified UTF-7).
    pub path: String,
    /// Last path segment, for display.
    pub name: String,
    pub delimiter: Option<String>,
    pub role: FolderRole,
    pub unread: u32,
    pub total: u32,
    /// Hidden from the sidebar (e.g. \Noselect containers).
    pub selectable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct Address {
    pub name: Option<String>,
    pub email: String,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Flags {
    pub seen: bool,
    pub flagged: bool,
    pub answered: bool,
    pub draft: bool,
}

/// Spark-style smart inbox grouping, computed on ingest.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, Default)]
#[serde(try_from = "String", into = "String")]
pub enum Category {
    /// Mail from real people (default).
    #[default]
    People,
    /// Automated / transactional (no-reply, Auto-Submitted, receipts, alerts).
    Notification,
    /// Bulk / mailing lists (List-Unsubscribe, List-Id, Precedence: bulk).
    Newsletter,
    Unsorted,
    Custom(u32),
}

impl Category {
    pub fn key(self) -> String {
        match self {
            Self::People => "people".into(),
            Self::Notification => "notification".into(),
            Self::Newsletter => "newsletter".into(),
            Self::Unsorted => "unsorted".into(),
            Self::Custom(id) => format!("custom-{id}"),
        }
    }

    pub fn parse(key: &str) -> Option<Self> {
        Some(match key {
            "people" => Self::People,
            "notification" | "notifications" => Self::Notification,
            "newsletter" | "newsletters" => Self::Newsletter,
            "unsorted" => Self::Unsorted,
            key => Self::Custom(key.strip_prefix("custom-")?.parse().ok()?),
        })
    }
}

impl TryFrom<String> for Category {
    type Error = &'static str;

    fn try_from(key: String) -> Result<Self, Self::Error> {
        Self::parse(&key).ok_or("Unknown inbox category")
    }
}

impl From<Category> for String {
    fn from(category: Category) -> Self {
        category.key()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InboxGroup {
    pub category: Category,
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AutoCategorization {
    pub provider_id: String,
    pub model: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InboxGrouping {
    pub revision: u64,
    pub next_id: u32,
    pub groups: Vec<InboxGroup>,
    pub automatic: Option<AutoCategorization>,
}

impl InboxGrouping {
    pub fn effective(&self, category: Category) -> Category {
        if self.groups.iter().any(|group| group.category == category) {
            category
        } else {
            Category::Unsorted
        }
    }

    pub fn name(&self, category: Category) -> &str {
        self.groups.iter().find(|group| group.category == category)
            .map_or("Unsorted", |group| group.name.as_str())
    }

    pub fn bundles(&self) -> impl Iterator<Item = &InboxGroup> {
        self.groups.iter().filter(|group| group.category != Category::People)
    }
}

impl Default for InboxGrouping {
    fn default() -> Self {
        Self {
            revision: 0,
            next_id: 1,
            groups: [
                (Category::People, "People", "Personal conversations and direct email from people."),
                (Category::Notification, "Notifications", "Automated receipts, alerts and account updates."),
                (Category::Newsletter, "Newsletters", "Mailing lists, newsletters and bulk promotions."),
            ].into_iter().map(|(category, name, description)| InboxGroup {
                category, name: name.into(), description: description.into(),
            }).collect(),
            automatic: None,
        }
    }

}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MessageSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snoozed_until: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resurfaced_at: Option<i64>,
    #[serde(default)]
    pub tag_ids: Vec<u32>,
    /// A sparse IMAP search hit outside the paginated cache.
    #[serde(default)]
    pub search_only: bool,
    pub id: MessageId,
    pub account_id: AccountId,
    pub folder_id: FolderId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id_header: Option<String>,
    /// Stable conversation key (root Message-ID hash, or Gmail X-GM-THRID).
    pub thread_id: String,
    pub from: Address,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub subject: String,
    /// First ~200 chars of plain text, whitespace collapsed.
    pub snippet: String,
    pub date: UnixMs,
    pub flags: Flags,
    pub has_attachments: bool,
    pub category: Category,
    pub size: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Attachment {
    /// MIME part path (IMAP section, e.g. "2" or "1.2") or index for POP3.
    pub part_id: String,
    pub filename: String,
    pub mime_type: String,
    pub size: u32,
    pub inline: bool,
    pub content_id: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RsvpStatus {
    NeedsAction,
    Accepted,
    Tentative,
    Declined,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CalendarAttendee {
    pub email: String,
    pub name: Option<String>,
    pub status: RsvpStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CalendarInvite {
    /// MIME `part_id` of the `.ics` / `text/calendar` part.
    pub part_id: String,
    /// iTIP method (`REQUEST`, `CANCEL`, `REPLY`, `PUBLISH`).
    pub method: String,
    pub uid: String,
    pub summary: String,
    /// Start timestamp in Unix ms when parseable (UTC or all-day).
    pub start_ms: Option<UnixMs>,
    /// End timestamp in Unix ms when parseable.
    pub end_ms: Option<UnixMs>,
    pub all_day: bool,
    /// Raw iCalendar date/time value (e.g. `20261117T110000`) for TZID display.
    pub start_raw: Option<String>,
    pub end_raw: Option<String>,
    pub timezone: Option<String>,
    pub location: Option<String>,
    /// Video meeting URL (Google Meet, Zoom, Teams, Webex) if detected.
    pub meeting_url: Option<String>,
    pub organizer: Option<Address>,
    pub attendees: Vec<CalendarAttendee>,
    pub sequence: u32,
    pub cancelled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RsvpRequest {
    #[serde(default)]
    pub part_id: Option<String>,
    pub status: RsvpStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RsvpResponse {
    pub ok: bool,
    pub status: RsvpStatus,
    pub organizer: String,
}

/// `GET /api/messages/:id` — full message. HTML is returned raw; the client
/// renders it inside a sandboxed iframe (no scripts, remote images blocked
/// until the user allows them, CSP set via srcdoc meta tag).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MessageDetail {
    pub summary: MessageSummary,
    pub message_id_header: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    pub reply_to: Vec<Address>,
    pub bcc: Vec<Address>,
    pub text: Option<String>,
    pub html: Option<String>,
    pub attachments: Vec<Attachment>,
    pub list_unsubscribe: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite: Option<CalendarInvite>,
}

/// `GET /api/messages?folder_id=&before=&limit=` or
/// `GET /api/messages?view=unified_inbox|pinned&before=&limit=`
/// Paging beyond the locally cached window fetches older mail from the
/// server on demand.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MessagePage {
    pub messages: Vec<MessageSummary>,
    /// Pass as `before` for the next page; `None` when exhausted.
    pub next_before: Option<UnixMs>,
}

/// `GET /api/threads/:thread_id` — all cached messages in a conversation,
/// oldest first, across folders of the same account.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Thread {
    pub thread_id: String,
    pub messages: Vec<MessageSummary>,
}

// ---------------------------------------------------------------------------
// Delta sync (powers offline mode)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CategoryCount {
    pub total: u32,
    pub unread: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AccountInboxCounts {
    pub account_id: AccountId,
    pub pinned: CategoryCount,
    pub people: CategoryCount,
    pub notification: CategoryCount,
    pub newsletter: CategoryCount,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub custom: std::collections::BTreeMap<u32, CategoryCount>,
}

impl AccountInboxCounts {
    pub fn bucket(&self, category: Category) -> CategoryCount {
        match category {
            Category::People | Category::Unsorted => self.people,
            Category::Notification => self.notification,
            Category::Newsletter => self.newsletter,
            Category::Custom(id) => self.custom.get(&id).copied().unwrap_or_default(),
        }
    }

    pub fn bucket_mut(&mut self, category: Category) -> &mut CategoryCount {
        match category {
            Category::People | Category::Unsorted => &mut self.people,
            Category::Notification => &mut self.notification,
            Category::Newsletter => &mut self.newsletter,
            Category::Custom(id) => self.custom.entry(id).or_default(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct InboxCounts {
    pub accounts: Vec<AccountInboxCounts>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub snoozed_unread: std::collections::BTreeMap<FolderId, u32>,
}

/// `GET /api/changes?since=<cursor>&limit=<n>`
///
/// The tenant store keeps a monotonically increasing `change_seq`. Every
/// insert/update of an account, folder or message stamps the row with the
/// next seq; deletions are recorded as tombstones. The client keeps the last
/// `cursor` in IndexedDB and polls (or is nudged over the event socket).
/// `since=0` returns the full cached window (paged with `more`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Changes {
    pub cursor: i64,
    pub more: bool,
    /// Client must drop its cache and restart from `since=0`
    /// (tombstones expired or store was rebuilt).
    pub reset: bool,
    pub accounts: Vec<Account>,
    pub folders: Vec<Folder>,
    pub messages: Vec<MessageSummary>,
    pub deleted_accounts: Vec<AccountId>,
    pub deleted_folders: Vec<FolderId>,
    pub deleted_messages: Vec<MessageId>,
    /// Present when user settings changed since `since`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<Settings>,
    /// Authoritative per-account conversation counts for Smart Inbox categories
    /// and Pinned so badges and headers don't depend on how many pages are loaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inbox_counts: Option<InboxCounts>,
}

// ---------------------------------------------------------------------------
// Mutations
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MessageAction {
    MarkRead,
    MarkUnread,
    /// "Pin" in the UI == IMAP \Flagged.
    Pin,
    Unpin,
    Archive,
    Trash,
    /// Permanent delete (only from Trash, Spam or Drafts).
    Delete,
    Spam,
    NotSpam,
    Move { folder_id: FolderId },
    /// Reclassify messages into a Smart Inbox category (and optionally remember for the sender).
    SetCategory {
        category: Category,
        #[serde(default)]
        remember_sender: bool,
    },
}

/// `POST /api/messages/actions`
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActionRequest {
    pub client_op_id: String,
    pub ids: Vec<MessageId>,
    pub action: MessageAction,
}

/// One operation inside a [`BatchActionRequest`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActionOp {
    pub ids: Vec<MessageId>,
    pub action: MessageAction,
}

/// `POST /api/messages/actions/batch` — apply multiple optimistic actions in a
/// single round-trip (executed in order, coalesced per account).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BatchActionRequest {
    pub client_op_id: String,
    pub actions: Vec<ActionOp>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OutgoingAttachment {
    pub filename: String,
    pub mime_type: String,
    /// Standard base64.
    pub data: String,
}

/// Image fetch activity for an opt-in sent message. Timestamps are Unix milliseconds.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpenTrackingActivity {
    pub first_fetch_at: Option<UnixMs>,
    pub first_automatic_at: Option<UnixMs>,
    pub expires_at: UnixMs,
}

/// `POST /api/send`
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SendRequest {
    pub client_op_id: String,
    pub account_id: AccountId,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub subject: String,
    pub text: String,
    pub html: Option<String>,
    /// Message being replied to (sets In-Reply-To/References, \Answered).
    pub reply_to_id: Option<MessageId>,
    pub forward_of_id: Option<MessageId>,
    pub attachments: Vec<OutgoingAttachment>,
    /// Override the sender’s default for this message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_open: Option<bool>,
    /// Schedule for later (stored server side, sent by the tenant alarm).
    pub send_at: Option<UnixMs>,
    /// Synced server draft message to delete after sending succeeds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_message_id: Option<MessageId>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SendResponse {
    pub queued: bool,
    pub message_id_header: String,
}

/// `POST /api/drafts` — save or update a draft in the account's Drafts folder.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SaveDraftRequest {
    pub client_op_id: String,
    pub account_id: AccountId,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub subject: String,
    pub text: String,
    pub html: Option<String>,
    pub reply_to_id: Option<MessageId>,
    pub forward_of_id: Option<MessageId>,
    #[serde(default)]
    pub attachments: Vec<OutgoingAttachment>,
    /// Existing server draft to replace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace_message_id: Option<MessageId>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SaveDraftResponse {
    pub message: MessageSummary,
}

/// Connection metadata safe to display after saving the write-only key.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ManagedAiProvider {
    OpenCodeGo,
    OpenRouter,
}

impl ManagedAiProvider {
    pub fn name(self) -> &'static str {
        match self {
            Self::OpenCodeGo => "OpenCode Go",
            Self::OpenRouter => "OpenRouter",
        }
    }

    pub const fn chat_base(self) -> &'static str {
        match self {
            Self::OpenCodeGo => "https://opencode.ai/inference/go/openai/v1",
            Self::OpenRouter => "https://openrouter.ai/api/v1",
        }
    }

    pub fn default_reply_model(self) -> &'static str {
        match self {
            // Go documents general-purpose use of Decisions and coding use of chat.
            Self::OpenCodeGo => "",
            Self::OpenRouter => "openrouter/auto",
        }
    }

    pub fn decision_model(self) -> &'static str {
        match self {
            Self::OpenCodeGo => "jev-1.14",
            Self::OpenRouter => "typesafe/jev-1.14",
        }
    }

    pub fn from_endpoint(endpoint: &str) -> Option<Self> {
        match endpoint.trim_end_matches('/').trim_end_matches("/chat/completions") {
            "https://opencode.ai/inference/go/openai/v1" | "https://opencode.ai/zen/go/v1" => Some(Self::OpenCodeGo),
            "https://openrouter.ai/api/v1" => Some(Self::OpenRouter),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplyProvider {
    pub id: String,
    pub name: String,
    pub endpoint: String,
    pub model: String,
    pub has_key: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SaveReplyProvider {
    #[serde(default)]
    pub managed: Option<ManagedAiProvider>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub model: String,
    /// None keeps the key only when the endpoint is unchanged; empty clears it.
    pub api_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplyModel {
    pub id: String,
    pub name: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct GenerateReply {
    pub message_id: Option<MessageId>,
    pub provider_id: Option<String>,
    pub endpoint: String,
    pub model: Option<String>,
    pub context: Option<String>,
    pub revision: Option<DraftRevision>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DraftRevision {
    pub draft: GeneratedReply,
    pub instructions: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeneratedReply {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplyPrompt {
    pub instructions: String,
}

/// Permission for one MCP tool on one agent connection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpPermission {
    #[default]
    Deny,
    Ask,
    Allow,
}

/// A plain-text message proposed by an assistant.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssistantMail {
    pub account_id: AccountId,
    pub to: Vec<String>,
    pub subject: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AssistantAction {
    Tool {
        name: String,
        arguments: serde_json::Value,
        #[serde(default)]
        preview: McpReviewPreview,
    },
    Send { mail: AssistantMail },
    Schedule { mail: AssistantMail, send_at: UnixMs },
    Delete { message: MessageSummary, permanent: bool },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct McpReviewPreview {
    pub title: String,
    pub messages: Vec<McpReviewMessage>,
    pub destination: Option<String>,
    pub message_locations: std::collections::BTreeMap<MessageId, FolderId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpReviewMessage {
    pub id: MessageId,
    pub subject: String,
    pub sender: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssistantReview {
    pub id: String,
    pub provider: String,
    pub expires_at: UnixMs,
    pub action: AssistantAction,
}

/// `POST /api/accounts/:id/detect-signature`
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DetectedSignature {
    pub signature: Option<String>,
    pub source: Option<String>,
}

/// `POST /api/accounts/:id/sync-signature`
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SyncSignatureRequest {
    /// When set, enables or disables ongoing provider signature sync.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// When set, saves this signature locally and pushes it to the provider if supported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_signature: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SyncSignatureResponse {
    pub account: Account,
    /// Where the synced signature came from (`"gmail_api"`, `"sent_mail"`, `"manual"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// True if a signature was pulled from the provider or Sent mail.
    #[serde(default)]
    pub pulled: bool,
    /// True if the signature was pushed to the provider API.
    #[serde(default)]
    pub pushed: bool,
    /// True if pushing failed due to missing OAuth write scope (user should reconnect).
    #[serde(default)]
    pub needs_reauth: bool,
    /// Optional human-readable note for the UI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// `POST /api/messages/recategorize`
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RecategorizeResponse {
    pub updated: u32,
    #[serde(default)]
    pub queued: u32,
}

/// Generic `{ "ok": true }` / error body.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OkResponse {
    pub ok: bool,
}

/// Every non-2xx response has this JSON body.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ApiError {
    /// Machine readable: "unauthorized", "not_found", "bad_request",
    /// "auth_failed", "connection_failed", "rate_limited", "internal".
    pub code: String,
    pub message: String,
}

// ---------------------------------------------------------------------------
// Search
// ---------------------------------------------------------------------------

/// `GET /api/search?q=&account_id=&limit=&scope=server` searches IMAP.
/// Without a scope, searches cached mail
/// (SQLite FTS5 on subject, from, to, snippet, body text when cached).
/// Supports `from:`, `to:`, `subject:`, `has:attachment`, `is:unread`,
/// `is:pinned` operators.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SearchResults {
    pub messages: Vec<MessageSummary>,
    #[serde(default)]
    pub incomplete: bool,
}

/// A snapshot of matches from an in-progress or completed search.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SearchUpdate {
    pub done: bool,
    pub results: SearchResults,
}

// ---------------------------------------------------------------------------
// Notifications
// ---------------------------------------------------------------------------

/// `GET /api/push/vapid` -> `{ "public_key": "<base64url uncompressed P-256>" }`
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VapidKey {
    pub public_key: String,
}

/// `POST /api/push/subscribe` / `POST /api/push/unsubscribe`
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PushSubscription {
    pub endpoint: String,
    pub keys: PushKeys,
    /// Free-form device label, e.g. "Chrome on Android".
    pub device: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PushKeys {
    pub p256dh: String,
    pub auth: String,
}

/// Set a reminder for inbox messages, or clear it with a null timestamp.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnoozeRequest {
    pub ids: Vec<MessageId>,
    pub until: Option<i64>,
}

/// JSON payload inside an encrypted Web Push message (service worker shows
/// it with `showNotification`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PushPayload {
    pub title: String,
    pub body: String,
    /// Groups notifications per account (`tag` in showNotification).
    pub tag: String,
    /// In-app route to open on click, e.g. `/#/message/123`.
    pub url: String,
    pub account_id: AccountId,
    pub message_id: Option<MessageId>,
    pub unread_total: u32,
}

/// Messages sent by the server over the live event WebSocket
/// (`GET /api/events`, upgraded; served by the tenant Durable Object using
/// hibernatable WebSockets).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerEvent {
    /// Something changed: client should call `/api/changes?since=`.
    Changed { cursor: i64 },
    NewMail {
        account_id: AccountId,
        messages: Vec<MessageSummary>,
    },
    SnoozeEnded { messages: Vec<MessageSummary> },
    AccountStatus {
        account_id: AccountId,
        status: AccountStatus,
    },
}

/// Messages the client may send over the event socket.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientEvent {
    /// App is in the foreground: server should sync more often.
    Foreground,
    Background,
    /// Request an immediate sync of one or all accounts.
    SyncNow { account_id: Option<AccountId> },
    Ping,
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

pub const TAG_EMOJIS: &[(&str, &str)] = &[
    ("🏷️", "Tag"), ("💼", "Briefcase"), ("💰", "Money"), ("🧾", "Receipt"),
    ("📦", "Package"), ("✈️", "Plane"), ("🏠", "Home"), ("🎓", "Graduation"),
    ("🛒", "Shopping cart"), ("❤️", "Heart"), ("⭐", "Star"), ("📌", "Pushpin"),
    ("📅", "Calendar"), ("💬", "Speech bubble"), ("📰", "Newspaper"), ("🎁", "Gift"),
    ("🔔", "Bell"), ("🚩", "Flag"), ("✅", "Check mark"), ("🛠️", "Tools"),
    ("💡", "Light bulb"), ("🎨", "Palette"), ("🌱", "Seedling"), ("🔒", "Lock"),
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MailTag {
    pub id: u32,
    pub name: String,
    pub color: String,
    pub emoji: String,
    /// An empty description excludes this tag from automatic tagging.
    pub criteria: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TagSettings {
    pub revision: u64,
    pub next_id: u32,
    pub tags: Vec<MailTag>,
    pub automatic: Option<AutoCategorization>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TagAssignment {
    pub ids: Vec<MessageId>,
    pub tag_id: u32,
    pub apply: bool,
}

/// `GET/PUT /api/settings` — per-user preferences synced across devices.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Settings {
    pub theme: Theme,
    pub smart_inbox: bool,
    #[serde(default)]
    pub inbox_grouping: InboxGrouping,
    #[serde(default)]
    pub tags: TagSettings,
    #[serde(default)]
    pub show_archived: bool,
    pub swipe_left: SwipeAction,
    pub swipe_right: SwipeAction,
    pub load_remote_images: bool,
    #[serde(default)]
    pub track_sent_opens: bool,
    pub undo_send_seconds: u32,
    pub density: Density,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: Theme::System,
            smart_inbox: true,
            inbox_grouping: InboxGrouping::default(),
            tags: TagSettings::default(),
            show_archived: false,
            swipe_left: SwipeAction::Archive,
            swipe_right: SwipeAction::ToggleRead,
            load_remote_images: false,
            track_sent_opens: false,
            undo_send_seconds: 5,
            density: Density::Comfortable,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SwipeAction {
    Archive,
    Trash,
    ToggleRead,
    Pin,
    None,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Density {
    Compact,
    Comfortable,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tagged_enums_roundtrip() {
        let a = MessageAction::Move { folder_id: 7 };
        let s = serde_json::to_string(&a).unwrap();
        assert_eq!(s, r#"{"type":"move","folder_id":7}"#);
        assert_eq!(serde_json::from_str::<MessageAction>(&s).unwrap(), a);
        let st = AccountStatus::AuthError { message: "x".into() };
        assert_eq!(
            serde_json::to_string(&st).unwrap(),
            r#"{"type":"auth_error","message":"x"}"#
        );
    }

    #[test]
    fn update_account_signature_double_option() {
        let color_only = UpdateAccount { color: Some("#10B981".into()), ..Default::default() };
        let j = serde_json::to_string(&color_only).unwrap();
        assert_eq!(j, r##"{"color":"#10B981"}"##);
        let back: UpdateAccount = serde_json::from_str(&j).unwrap();
        assert_eq!(back.signature, None);

        let clear = UpdateAccount { signature: Some(None), ..Default::default() };
        let j = serde_json::to_string(&clear).unwrap();
        assert_eq!(j, r#"{"signature":null}"#);
        let back: UpdateAccount = serde_json::from_str(&j).unwrap();
        assert_eq!(back.signature, Some(None));

        let set = UpdateAccount { signature: Some(Some("Best,\nAlex".into())), ..Default::default() };
        let j = serde_json::to_string(&set).unwrap();
        let back: UpdateAccount = serde_json::from_str(&j).unwrap();
        assert_eq!(back.signature, Some(Some("Best,\nAlex".into())));
    }

    #[test]
    fn batch_action_request_roundtrip() {
        let req = BatchActionRequest {
            client_op_id: "op_1".into(),
            actions: vec![
                ActionOp { ids: vec![1, 2], action: MessageAction::MarkRead },
                ActionOp { ids: vec![1, 2, 3], action: MessageAction::Archive },
            ],
        };
        let j = serde_json::to_string(&req).unwrap();
        let back: BatchActionRequest = serde_json::from_str(&j).unwrap();
        assert_eq!(back, req);
    }

    #[test]
    fn account_signature_sync_backwards_compat() {
        let legacy_json = r##"{
            "id": "acc_1",
            "email": "user@gmail.com",
            "display_name": "Alex",
            "color": "#1D6BF3",
            "provider": "gmail",
            "protocol": "imap",
            "auth_kind": "gmail_oauth",
            "incoming": {"host": "imap.gmail.com", "port": 993, "security": "tls"},
            "outgoing": {"host": "smtp.gmail.com", "port": 465, "security": "tls"},
            "username": "user@gmail.com",
            "status": {"type": "ok"},
            "notify": "people",
            "signature": null,
            "sort_order": 0,
            "last_sync_at": null,
            "created_at": 100
        }"##;
        let acc: Account = serde_json::from_str(legacy_json).unwrap();
        assert!(!acc.signature_sync);
        assert_eq!(acc.signature_source, None);
        assert!(acc.supports_provider_signature_sync());
    }
}
