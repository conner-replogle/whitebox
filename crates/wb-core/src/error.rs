use std::fmt;

/// Device-independent error.
#[derive(Debug)]
pub enum Error {
    /// A vendor/driver call failed: which operation and its return code.
    Hardware { op: &'static str, code: i32 },
    /// An OS-level failure (device node, sysfs, ...).
    Io(std::io::Error),
    /// The resource is held elsewhere (e.g. another process owns /dev/motor).
    Busy(&'static str),
    /// Invalid configuration or call sequence.
    Invalid(&'static str),
    /// Not available on this device or not enabled in its config.
    Unsupported(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Hardware { op, code } => write!(f, "{op} failed ({code})"),
            Error::Io(e) => write!(f, "io: {e}"),
            Error::Busy(what) => write!(f, "busy: {what}"),
            Error::Invalid(what) => write!(f, "invalid: {what}"),
            Error::Unsupported(what) => write!(f, "unsupported: {what}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;
