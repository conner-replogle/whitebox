use wb_core::Error;

pub(crate) fn imp(e: imp::Error) -> Error {
    Error::Hardware {
        op: e.op,
        code: e.code,
    }
}

pub(crate) fn io(op: &'static str) -> impl FnOnce(std::io::Error) -> Error {
    move |e| {
        if e.raw_os_error() == Some(16 /* EBUSY */) {
            Error::Busy(op)
        } else {
            Error::Io(e)
        }
    }
}
