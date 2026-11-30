//! Hardware binds between pipeline cells (FrameSource → [IVS] → Encoder).
use std::cell::RefCell;
use std::rc::{Rc, Weak};

use imp_sys as sys;

use crate::error::{check, teardown, usage, Result};
use crate::framesource::FsInner;

pub(crate) mod sealed {
    pub trait Sealed {}
}

/// The Rc'd inner state of a bindable cell.
pub(crate) trait Node {
    /// Where this node records the FrameSource at the root of its input
    /// chain (None for a FrameSource itself: it *is* a root).
    fn root_slot(&self) -> Option<&RefCell<Weak<FsInner>>>;
}

/// Something that can be a bind source or target. Sealed: implemented by
/// [`FrameSource`](crate::FrameSource), [`IvsGroup`](crate::IvsGroup) and
/// [`EncoderGroup`](crate::EncoderGroup).
#[allow(private_bounds, private_interfaces)]
pub trait BindPoint: sealed::Sealed {
    #[doc(hidden)]
    fn cell(&self) -> sys::IMPCell;
    #[doc(hidden)]
    fn node(&self) -> Rc<dyn Node>;
    /// The FrameSource at the root of the chain feeding (or being) this cell.
    #[doc(hidden)]
    fn root_source(&self) -> Option<Rc<FsInner>>;
}

/// An active `src → dst` bind. Keeps both ends alive; dropping it stops the
/// root FrameSource first (the vendor requires an idle source to unbind).
pub struct Binding {
    root: Option<Rc<FsInner>>,
    src: sys::IMPCell,
    dst: sys::IMPCell,
    _src_node: Rc<dyn Node>,
    dst_node: Rc<dyn Node>,
}

impl Binding {
    pub fn new<S: BindPoint, D: BindPoint>(src: &S, dst: &D) -> Result<Binding> {
        let root = src.root_source();
        if root.as_ref().is_some_and(|fs| fs.enabled.get()) {
            return Err(usage(
                "bind: the FrameSource must be bound before it is enabled",
            ));
        }
        let (mut s, mut d) = (src.cell(), dst.cell());
        check("IMP_System_Bind", unsafe {
            sys::IMP_System_Bind(&mut s, &mut d)
        })?;
        let dst_node = dst.node();
        if let Some(slot) = dst_node.root_slot() {
            *slot.borrow_mut() = root.as_ref().map(Rc::downgrade).unwrap_or_default();
        }
        Ok(Binding {
            root,
            src: s,
            dst: d,
            _src_node: src.node(),
            dst_node,
        })
    }
}

impl Drop for Binding {
    fn drop(&mut self) {
        if let Some(fs) = &self.root {
            fs.disable();
        }
        teardown("IMP_System_UnBind", unsafe {
            sys::IMP_System_UnBind(&mut self.src, &mut self.dst)
        });
        if let Some(slot) = self.dst_node.root_slot() {
            *slot.borrow_mut() = Weak::new();
        }
    }
}
