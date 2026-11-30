use core::fmt;

/// A failed libimp call: which operation, and the vendor return code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error {
    pub op: &'static str,
    pub code: i32,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} failed ({})", self.op, self.code)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = core::result::Result<T, Error>;

/// Map a libimp return code (0 = ok, anything else = failure) to a Result.
#[inline]
pub(crate) fn check(op: &'static str, ret: i32) -> Result<()> {
    if ret == 0 {
        Ok(())
    } else {
        Err(Error { op, code: ret })
    }
}

/// Teardown never aborts: log a failure and keep going so later steps still run.
#[inline]
pub(crate) fn teardown(op: &'static str, ret: i32) {
    if ret != 0 {
        log::warn!("teardown: {op} failed ({ret})");
    } else {
        log::trace!("teardown: {op}");
    }
}

/// An SDK-level invariant was violated before calling into libimp.
#[inline]
pub(crate) fn usage(op: &'static str) -> Error {
    Error {
        op,
        code: -22, /* EINVAL */
    }
}
