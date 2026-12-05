//! The system-template picker's identity, in the vocabulary crate.
//!
//! Lives here rather than in the implementation crate so any slice can ask
//! "is the picker open?" without depending on it for a one-line accessor.

use jinn_slices::SliceScopeId;

/// The system-template picker's dynamic scope (input-capturing: the filter is text).
#[must_use]
pub fn system_template_picker_scope() -> SliceScopeId {
    SliceScopeId::new("system-template", "picker")
}
