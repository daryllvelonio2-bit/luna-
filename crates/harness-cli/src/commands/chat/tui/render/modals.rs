//! modals — facade: one canonical frame (`frame`), grouped modal renderers
//! (`pickers`, `approval`, `misc`, `surfaces`). Bodies moved verbatim; `render_modal`
//! remains the single dispatch entry point.

pub(crate) mod approval;
pub(crate) mod frame;
pub(crate) mod misc;
pub(crate) mod pickers;
pub(crate) mod surfaces;

#[allow(unused_imports)]
use super::*;
pub(crate) use frame::*;

pub(crate) fn render_modal(
    frame: &mut Frame,
    screen: Rect,
    st: &mut TuiState,
    info: &super::FooterInfo<'_>,
) {
    // Each submodule clears `modal_rect` on entry and sets it only when it
    // renders its arm, so a non-matching earlier dispatcher must not gate
    // later ones: dispatch by trying all four in order; the first renderer
    // whose arm matches this modal draws it and records `modal_rect`.
    // (Gating on `modal_rect` here swallowed SkillsList/McpList: pickers
    // arms that set the rect late masked the match, and direct-rect arms
    // in pickers/misc left it set for non-matching later dispatchers.)
    approval::render_modal(frame, screen, st, info);
    pickers::render_modal(frame, screen, st, info);
    misc::render_modal(frame, screen, st, info);
    surfaces::render_modal(frame, screen, st, info);
}
