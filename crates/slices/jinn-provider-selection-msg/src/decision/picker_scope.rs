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

//! The decision-model picker's identity, in the vocabulary crate.

use jinn_slices::SliceScopeId;

/// The decision-model picker's dynamic scope (input-capturing: the filter is
/// text).
///
/// Namespaced per picker beside the reasoning picker's, so a slice that
/// wants to react to the menu being open matches this id alone.
#[must_use]
pub fn decision_picker_scope() -> SliceScopeId {
    SliceScopeId::new("provider-selection", "decision")
}
