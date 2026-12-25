//! Key and mouse mapping for the Git workspace pane (design §10.5).

use crate::mouse::{Click, Key, PanelInput, Scroll};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intent {
    Quit,
    Escape,
    Back,
    Refresh,
    SelectUp,
    SelectDown,
    Open,
    Stage,
    Unstage,
    Commit,
    Discard,
    Reset,
    KeepOurs,
    KeepTheirs,
    OpenEditor,
    ConflictMenu,
    CopySha,
    Search,
    NextMatch,
    NewTab,
    Prune,
    History,
    Reflog,
    Filter,
    ViewFile,
    ToggleLine,
    SelectHunk,
    ScrollUp,
    ScrollDown,
    Click(Click),
    ShiftClick(Click),
    RightClick(Click),
    Drag(Click),
    Release,
    Hover(Click),
    Focus(bool),
    Background((u8, u8, u8)),
    Wake,
    None,
}

pub fn map_input(input: PanelInput) -> Intent {
    match input {
        PanelInput::Click(click) => Intent::Click(click),
        PanelInput::ShiftClick(click) => Intent::ShiftClick(click),
        PanelInput::RightClick(click) => Intent::RightClick(click),
        PanelInput::Hover(click) => Intent::Hover(click),
        PanelInput::Drag(click) => Intent::Drag(click),
        PanelInput::Release => Intent::Release,
        PanelInput::Focus(gained) => Intent::Focus(gained),
        PanelInput::Background(rgb) => Intent::Background(rgb),
        PanelInput::Scroll(Scroll::Up) => Intent::ScrollUp,
        PanelInput::Scroll(Scroll::Down) => Intent::ScrollDown,
        PanelInput::Wake | PanelInput::StructuralWake | PanelInput::ViewWake => Intent::Wake,
        PanelInput::Key(key) => match key {
            Key::Up | Key::Char('k') => Intent::SelectUp,
            Key::Down | Key::Char('j') => Intent::SelectDown,
            Key::PageUp => Intent::ScrollUp,
            Key::PageDown => Intent::ScrollDown,
            Key::Enter => Intent::Open,
            Key::Backspace | Key::Char('b') => Intent::Back,
            Key::Escape => Intent::Escape,
            Key::Char('q') => Intent::Quit,
            Key::Char('r') => Intent::Refresh,
            Key::Char('s') => Intent::Stage,
            Key::Char('u') => Intent::Unstage,
            Key::Char('c') => Intent::Commit,
            Key::Char('d') => Intent::Discard,
            Key::Char('x') => Intent::Reset,
            // `a` stays SelectHunk here; on a conflicted row the pane treats
            // it as Mark resolved (hunk selection has no meaning there).
            Key::Char('o') => Intent::KeepOurs,
            Key::Char('O') => Intent::KeepTheirs,
            Key::Char('e') => Intent::OpenEditor,
            Key::Char('m') => Intent::ConflictMenu,
            Key::Char('y') => Intent::CopySha,
            Key::Char('/') => Intent::Search,
            Key::Char('n') => Intent::NextMatch,
            Key::Char('t') => Intent::NewTab,
            Key::Char('p') => Intent::Prune,
            Key::Char('h') => Intent::History,
            Key::Char('g') => Intent::Reflog,
            Key::Char('f') => Intent::Filter,
            Key::Char('v') => Intent::ViewFile,
            Key::Char(' ') => Intent::ToggleLine,
            Key::Char('a') => Intent::SelectHunk,
            Key::Char(_) => Intent::None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mouse::SgrReader;

    fn key(ch: char) -> Intent {
        map_input(PanelInput::Key(Key::Char(ch)))
    }

    #[test]
    fn keys_map_to_workspace_intents() {
        assert_eq!(map_input(PanelInput::Key(Key::Up)), Intent::SelectUp);
        assert_eq!(key('k'), Intent::SelectUp);
        assert_eq!(map_input(PanelInput::Key(Key::Down)), Intent::SelectDown);
        assert_eq!(key('j'), Intent::SelectDown);
        assert_eq!(map_input(PanelInput::Key(Key::Enter)), Intent::Open);
        assert_eq!(key('b'), Intent::Back);
        assert_eq!(map_input(PanelInput::Key(Key::Backspace)), Intent::Back);
        assert_eq!(key('q'), Intent::Quit);
        assert_eq!(map_input(PanelInput::Key(Key::Escape)), Intent::Escape);
        assert_eq!(key('r'), Intent::Refresh);
        assert_eq!(key('s'), Intent::Stage);
        assert_eq!(key('u'), Intent::Unstage);
        assert_eq!(key('c'), Intent::Commit);
        assert_eq!(key('d'), Intent::Discard);
        assert_eq!(key('x'), Intent::Reset);
        assert_eq!(key('o'), Intent::KeepOurs);
        assert_eq!(key('O'), Intent::KeepTheirs);
        assert_eq!(key('e'), Intent::OpenEditor);
        assert_eq!(key('m'), Intent::ConflictMenu);
        assert_eq!(key('y'), Intent::CopySha);
        assert_eq!(key('/'), Intent::Search);
        assert_eq!(key('n'), Intent::NextMatch);
        assert_eq!(key('t'), Intent::NewTab);
        assert_eq!(key('p'), Intent::Prune);
        assert_eq!(key('h'), Intent::History);
        assert_eq!(key('g'), Intent::Reflog);
        assert_eq!(key('f'), Intent::Filter);
        assert_eq!(key('v'), Intent::ViewFile);
        assert_eq!(key(' '), Intent::ToggleLine);
        assert_eq!(key('a'), Intent::SelectHunk);
    }

    #[test]
    fn mouse_events_map_to_intents() {
        assert_eq!(
            map_input(PanelInput::Click(Click { row: 2, col: 3 })),
            Intent::Click(Click { row: 2, col: 3 })
        );
        assert_eq!(
            map_input(PanelInput::ShiftClick(Click { row: 2, col: 3 })),
            Intent::ShiftClick(Click { row: 2, col: 3 })
        );
        assert_eq!(
            map_input(PanelInput::RightClick(Click { row: 2, col: 3 })),
            Intent::RightClick(Click { row: 2, col: 3 })
        );
        assert_eq!(
            map_input(PanelInput::Drag(Click { row: 1, col: 4 })),
            Intent::Drag(Click { row: 1, col: 4 })
        );
        assert_eq!(
            map_input(PanelInput::Hover(Click { row: 1, col: 4 })),
            Intent::Hover(Click { row: 1, col: 4 })
        );
        assert_eq!(map_input(PanelInput::Release), Intent::Release);
        assert_eq!(map_input(PanelInput::Scroll(Scroll::Up)), Intent::ScrollUp);
        assert_eq!(
            map_input(PanelInput::Scroll(Scroll::Down)),
            Intent::ScrollDown
        );
        assert_eq!(map_input(PanelInput::Focus(true)), Intent::Focus(true));
        assert_eq!(map_input(PanelInput::Focus(false)), Intent::Focus(false));
    }

    #[test]
    fn raw_sgr_stream_maps_to_drag_and_focus_intents() {
        let mut parser = SgrReader::new();
        let inputs = parser.feed_inputs(b"\x1b[<32;8;5M\x1b[<0;8;5m\x1b[I\x1b[O");
        let intents: Vec<Intent> = inputs.into_iter().map(map_input).collect();
        assert_eq!(
            intents,
            vec![
                Intent::Drag(Click { row: 4, col: 7 }),
                Intent::Release,
                Intent::Focus(true),
                Intent::Focus(false),
            ]
        );
    }
}
