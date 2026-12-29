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
#[allow(unused_imports)]

pub(crate) fn render_modal(
    frame: &mut Frame,
    screen: Rect,
    st: &mut TuiState,
    info: &super::FooterInfo<'_>,
) {
    st.modal_rect = None;
    approval::render_modal(frame, screen, st, info);
    if st.modal_rect.is_none() {
        pickers::render_modal(frame, screen, st, info);
    }
    if st.modal_rect.is_none() {
        misc::render_modal(frame, screen, st, info);
    }
    if st.modal_rect.is_none() {
        surfaces::render_modal(frame, screen, st, info);
    }
}
