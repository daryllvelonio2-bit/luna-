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
    // renders its arm. Dispatch must try all four in order (an earlier
    // non-matching dispatcher must not gate later ones — gating on
    // `modal_rect` swallowed SkillsList/McpList), but a later non-matching
    // dispatcher clears the rect the matching one just set. Preserve it:
    // after each call, a `Some` snapshot wins for the remainder of the frame
    // and is restored at the end if a later dispatcher cleared it without
    // setting its own.
    st.modal_rect = None;
    approval::render_modal(frame, screen, st, info);
    let rendered = st.modal_rect;
    pickers::render_modal(frame, screen, st, info);
    if st.modal_rect.is_none() {
        st.modal_rect = rendered;
    }
    let rendered = st.modal_rect.or(rendered);
    misc::render_modal(frame, screen, st, info);
    if st.modal_rect.is_none() {
        st.modal_rect = rendered;
    }
    let rendered = st.modal_rect.or(rendered);
    surfaces::render_modal(frame, screen, st, info);
    if st.modal_rect.is_none() {
        st.modal_rect = rendered;
    }
}
