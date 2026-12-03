// Copyright (C) 2026 Jayson Lennon
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as
// published by the Free Software Foundation, either version 3 of the
// License, or (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU Affero General Public License for more details.
//
// You should have received a copy of the GNU Affero General Public License
// along with this program.  If not, see <https://www.gnu.org/licenses/>.

//! The decision-model picker's identity, rows, and state, in the vocabulary
//! crate.
//!
//! Mirrors [`super::reasoning`]: a picker whose only home is the
//! provider-selection slice, whose scope is its public handle, and whose
//! payload nothing in the kernel holds a second copy of.

mod picker_entry;
mod picker_scope;
mod picker_state;

pub use picker_entry::DecisionModelEntry;
pub use picker_entry::decision_row;
pub use picker_scope::decision_picker_scope;
pub use picker_state::DecisionPickerState;
pub use picker_state::RESULTS_VIEWPORT_FALLBACK;
pub use picker_state::decision_picker_slot;
