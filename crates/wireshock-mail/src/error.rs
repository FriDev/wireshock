use thiserror::Error;

#[derive(Debug, Error)]
pub enum MailError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// Server rejected credentials (IMAP NO/BAD on LOGIN/AUTHENTICATE, SMTP 535,
    /// POP3 -ERR on PASS). Maps to `AccountStatus::AuthError`.
    #[error("authentication failed: {0}")]
    Auth(String),
    /// Server answered NO/BAD/-ERR/4xx/5xx to a command.
    #[error("server error: {0}")]
    Server(String),
    #[error("message UID {0} not found")]
    MessageMissing(u32),
    /// Could not parse a server response.
    #[error("protocol error: {0}")]
    Protocol(String),
    /// Connection closed unexpectedly.
    #[error("connection closed")]
    Closed,
    #[error("unsupported: {0}")]
    Unsupported(String),
}

impl MailError {
    pub fn is_auth(&self) -> bool {
        matches!(self, MailError::Auth(_))
    }
}

pub type Result<T> = std::result::Result<T, MailError>;
