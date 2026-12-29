//! modals::surfaces — Full-surface arms delegated to drawer/inspector renderers in `render::draw`.

use super::super::*;
use super::*;

pub(super) fn render_modal(
    frame: &mut Frame,
    screen: Rect,
    st: &mut TuiState,
    info: &FooterInfo<'_>,
) {
    st.modal_rect = None;
    let spinner_tick = st.spinner_tick;
    match &mut st.modal {
        ActiveModal::SubagentsModal {
            items,
            jobs,
            tab,
            selected,
            active_only,
            ..
        } => {
            let rect = drawer_rect(screen);
            st.modal_rect = Some(rect);
            render_drawer(
                frame,
                rect,
                items,
                jobs,
                *tab,
                *selected,
                *active_only,
                spinner_tick,
            );
        }
        ActiveModal::SubagentInspector { .. } => {
            // Rendered full-TUI in `render::draw` (no floating popup box).
        }
        ActiveModal::JobInspector { .. } => {
            // Rendered full-TUI in `render::draw` (no floating popup box).
        }
        ActiveModal::TeamGrid => {
            // Rendered full-TUI in `render::draw` (no floating popup box).
        }
        _ => {}
    }
}
