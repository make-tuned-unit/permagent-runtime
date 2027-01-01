//! Acting on the element that was looked at and judged, or on nothing.
//!
//! A snapshot leaves no live handle behind, only a [`Locator`]. This module
//! finds the element again, decides from plain data whether it is still the one
//! in the snapshot ([`is_still`]) and no riskier than what the gate judged, and
//! only then sends the event. [`LiveUi`] is the part of the accessibility
//! interface this takes: `macos.rs` implements it, and the tests drive the same
//! code against an invented window tree.

use super::denylist::DenyPolicy;
use super::focus_guard::Observed;
use super::gate::{
    classify_locator, pre_event_check_waiting, require_same_risk, FocusPolicy, Target,
    FOCUS_REGAIN_POLL, FOCUS_REGAIN_WAIT,
};
use super::tree::{is_secure, is_sheet, Ctx, Locator, RawElement, WindowIdentity};

const STALE_MSG: &str = "the element at this ref no longer matches the snapshot — the UI \
                         changed; take a fresh desktop_tree snapshot and use a new ref";

/// A new snapshot cannot help here, so this must not read like [`STALE_MSG`].
const TWIN_WINDOWS_MSG: &str = "two windows of this app have the same title, document and \
                                place, so it is not certain which one this ref is in. Nothing \
                                was sent. Ask the user to move or close one of them, then take a \
                                fresh desktop_tree snapshot";

/// One running app as the accessibility interface shows it.
pub trait LiveUi {
    /// A live element. It stays the same element when windows change order.
    type Node;

    /// What is frontmost right now; an `Err` refuses the event.
    fn observe_focus(&self) -> Result<Observed, String>;
    /// The app's top-level windows, in any order.
    fn windows(&self) -> Result<Vec<(Self::Node, WindowIdentity)>, String>;
    /// All `AXChildren` at their raw index; `None` for an empty entry.
    fn children(&self, node: &Self::Node) -> Result<Vec<Option<Self::Node>>, String>;
    /// Role, subrole, title and description, without children. The value only
    /// of static text, which can hold the question of a sheet; never of a
    /// field. `None` when the element tells no role.
    fn read(&self, node: &Self::Node) -> Option<RawElement>;
    fn press(&self, node: &Self::Node) -> Result<(), String>;
    fn set_value(&self, node: &Self::Node, text: &str) -> Result<(), String>;
}

/// Is this still the thing in the snapshot? `element` is `None` while only the
/// window has been found. An attribute that was missing and is there now is a
/// change like any other. A window that told no frame is never recognized.
pub fn is_still(then: &Locator, window: &WindowIdentity, element: Option<&RawElement>) -> bool {
    let same_window = then.window.frame.is_some() && then.window == *window;
    same_window
        && element.is_none_or(|now| {
            now.role == then.role
                && now.subrole == then.subrole
                && now.title == then.title
                && now.description == then.description
        })
}

/// Press the element `target` points at.
pub fn press(ui: &impl LiveUi, target: &Target, focus: &FocusPolicy) -> Result<(), String> {
    ui.press(&aim(ui, "desktop_click", target, focus)?)
}

/// Replace the value of the text field `target` points at.
pub fn set_value(
    ui: &impl LiveUi,
    target: &Target,
    text: &str,
    focus: &FocusPolicy,
) -> Result<(), String> {
    ui.set_value(&aim(ui, "desktop_type", target, focus)?, text)
}

/// The live element an event may be sent to right now.
fn aim<U: LiveUi>(
    ui: &U,
    tool: &str,
    target: &Target,
    focus: &FocusPolicy,
) -> Result<U::Node, String> {
    guard_event(ui, target, focus, true)?;
    let (node, window, ctx) = find(ui, &target.locator)?;
    // Re-check right before the event, with no waiting: focus or the turn may
    // have changed during the wait or the search. The labels are read last.
    guard_event(ui, target, focus, false)?;
    let is_window = target.locator.path.len() == 1;
    let now = read(ui, &node, is_window)?;
    let ctx = ctx.enter(&now, is_window);
    check_live(tool, target, &window, &now, &ctx)?;
    Ok(node)
}

/// The deny-list + focus guard. An event follows the last one with nothing but
/// the reading of its own element in between.
fn guard_event(
    ui: &impl LiveUi,
    target: &Target,
    focus: &FocusPolicy,
    may_wait: bool,
) -> Result<(), String> {
    // After an owner Allow inside Permagent's window, Permagent is frontmost:
    // a call whose approval was just delivered waits (bounded) for the owner to
    // switch back. Never activates the target. The cancellation token is
    // checked on every poll and again before returning.
    pre_event_check_waiting(
        target,
        || ui.observe_focus(),
        &DenyPolicy::from_config(),
        if may_wait && focus.wait_after_approval {
            FOCUS_REGAIN_WAIT
        } else {
            std::time::Duration::ZERO
        },
        FOCUS_REGAIN_POLL,
        std::thread::sleep,
        || focus.cancel.is_cancelled(),
    )
}

/// Find the window by what identifies it, then the element by its path. The
/// index of the window is not used: windows change places in the list whenever
/// one comes to the front. Returns the context the element is in, itself not
/// yet entered.
fn find<U: LiveUi>(ui: &U, locator: &Locator) -> Result<(U::Node, WindowIdentity, Ctx), String> {
    let Some((_, path)) = locator.path.split_first() else {
        return Err("invalid element locator (empty path)".to_string());
    };
    let mut same = ui
        .windows()?
        .into_iter()
        .filter(|(_, window)| is_still(locator, window, None));
    let (mut node, window) = same.next().ok_or(STALE_MSG)?;
    if same.next().is_some() {
        return Err(TWIN_WINDOWS_MSG.to_string());
    }
    let mut ctx = Ctx::default();
    for (depth, &idx) in path.iter().enumerate() {
        let is_window = depth == 0;
        ctx = ctx.enter(&read(ui, &node, is_window)?, is_window);
        node = ui
            .children(&node)?
            .into_iter()
            .nth(idx)
            .flatten()
            .ok_or(STALE_MSG)?;
    }
    Ok((node, window, ctx))
}

/// [`LiveUi::read`], and of a sheet also the children: one of them can hold its
/// question.
fn read<U: LiveUi>(ui: &U, node: &U::Node, is_window: bool) -> Result<RawElement, String> {
    let mut el = ui.read(node).ok_or(STALE_MSG)?;
    if !is_window && is_sheet(&el) {
        el.children = ui
            .children(node)?
            .iter()
            .flatten()
            .filter_map(|child| ui.read(child))
            .collect();
    }
    Ok(el)
}

/// May the event go to the element that now says `now`, in the window `window`
/// and the context `ctx`? Plain data only.
fn check_live(
    tool: &str,
    target: &Target,
    window: &WindowIdentity,
    now: &RawElement,
    ctx: &Ctx,
) -> Result<(), String> {
    // Never type into a secure field, even if the snapshot raced a field
    // switching to secure entry.
    if tool == "desktop_type" && is_secure(&now.role, now.subrole.as_deref()) {
        return Err("refusing to type into a secure (password) field".to_string());
    }
    let then = &target.locator;
    let mut live = target.clone();
    live.locator.role = now.role.clone();
    live.locator.subrole = now.subrole.clone();
    live.locator.title = now.title.clone();
    live.locator.description = now.description.clone();
    live.locator.context_title = ctx.context_title.clone();
    live.locator.in_sheet = ctx.in_sheet;
    // Before the identity check: "it is Delete now" says more than "it changed".
    require_same_risk(tool, target, &live)?;
    // What the owner allowed names the sheet ("Delete 3 files?"): under another
    // question a consequential action is another action. A harmless one is not:
    // the title of a progress sheet changes all the time, and Cancel must work.
    let other_question = live.locator.in_sheet != then.in_sheet
        || (live.locator.context_title != then.context_title
            && (classify_locator(tool, &live.locator).is_some()
                || classify_locator(tool, then).is_some()));
    if other_question || !is_still(then, window, Some(now)) {
        return Err(STALE_MSG.to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::platform_extensions::desktop::tree::{
        build_snapshot, Frame, SnapshotOptions,
    };
    use std::cell::RefCell;
    use tokio_util::sync::CancellationToken;

    const PID: i32 = 42;
    const APP: &str = "Fixture";
    const BUNDLE: &str = "com.example.fixture";

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct NodeRef {
        window: usize,
        path: Vec<usize>,
    }

    struct FakeWindow {
        id: &'static str,
        root: RawElement,
    }

    struct FakeUi {
        windows: Vec<FakeWindow>,
        focused_title: Option<String>,
        pressed: RefCell<Vec<(&'static str, Vec<usize>)>>,
        typed: RefCell<Vec<(&'static str, Vec<usize>, String)>>,
    }

    impl FakeUi {
        fn new(windows: Vec<FakeWindow>, focused_title: Option<&str>) -> Self {
            Self {
                windows,
                focused_title: focused_title.map(str::to_string),
                pressed: RefCell::new(Vec::new()),
                typed: RefCell::new(Vec::new()),
            }
        }

        fn lookup(&self, node: &NodeRef) -> Option<&RawElement> {
            let mut cur = &self.windows.get(node.window)?.root;
            for &idx in &node.path {
                cur = cur.children.get(idx)?;
            }
            Some(cur)
        }
    }

    impl LiveUi for FakeUi {
        type Node = NodeRef;

        fn observe_focus(&self) -> Result<Observed, String> {
            Ok(Observed {
                pid: PID,
                bundle_id: Some(BUNDLE.to_string()),
                window_title: self.focused_title.clone(),
                document_path: None,
                url: None,
            })
        }

        fn windows(&self) -> Result<Vec<(NodeRef, WindowIdentity)>, String> {
            Ok(self
                .windows
                .iter()
                .enumerate()
                .map(|(i, w)| {
                    (
                        NodeRef {
                            window: i,
                            path: Vec::new(),
                        },
                        WindowIdentity::of(&w.root),
                    )
                })
                .collect())
        }

        fn children(&self, node: &NodeRef) -> Result<Vec<Option<NodeRef>>, String> {
            let Some(el) = self.lookup(node) else {
                return Ok(Vec::new());
            };
            Ok((0..el.children.len())
                .map(|idx| {
                    let mut path = node.path.clone();
                    path.push(idx);
                    Some(NodeRef {
                        window: node.window,
                        path,
                    })
                })
                .collect())
        }

        fn read(&self, node: &NodeRef) -> Option<RawElement> {
            let el = self.lookup(node)?;
            // Mirrors `LiveApp::read`: never returns children (the seam fetches
            // those for sheets) and reads `value` only for static text.
            Some(RawElement {
                role: el.role.clone(),
                subrole: el.subrole.clone(),
                title: el.title.clone(),
                description: el.description.clone(),
                value: if el.role == "AXStaticText" {
                    el.value.clone()
                } else {
                    None
                },
                ..Default::default()
            })
        }

        fn press(&self, node: &NodeRef) -> Result<(), String> {
            self.pressed
                .borrow_mut()
                .push((self.windows[node.window].id, node.path.clone()));
            Ok(())
        }

        fn set_value(&self, node: &NodeRef, text: &str) -> Result<(), String> {
            self.typed.borrow_mut().push((
                self.windows[node.window].id,
                node.path.clone(),
                text.to_string(),
            ));
            Ok(())
        }
    }

    fn frame(x: f64, y: f64) -> Frame {
        Frame {
            x,
            y,
            w: 600.0,
            h: 400.0,
        }
    }

    fn button(title: Option<&str>, description: Option<&str>) -> RawElement {
        RawElement {
            role: "AXButton".to_string(),
            title: title.map(str::to_string),
            description: description.map(str::to_string),
            actions: vec!["AXPress".to_string()],
            ..Default::default()
        }
    }

    fn field(title: &str) -> RawElement {
        RawElement {
            role: "AXTextField".to_string(),
            title: Some(title.to_string()),
            ..Default::default()
        }
    }

    fn static_text(value: &str) -> RawElement {
        RawElement {
            role: "AXStaticText".to_string(),
            value: Some(value.to_string()),
            ..Default::default()
        }
    }

    fn window(
        title: Option<&str>,
        document: Option<&str>,
        at: Option<Frame>,
        children: Vec<RawElement>,
    ) -> RawElement {
        RawElement {
            role: "AXWindow".to_string(),
            title: title.map(str::to_string),
            document: document.map(str::to_string),
            frame: at,
            children,
            ..Default::default()
        }
    }

    fn sheet(question: &str, buttons: Vec<RawElement>) -> RawElement {
        let mut children = vec![static_text(question)];
        children.extend(buttons);
        RawElement {
            role: "AXSheet".to_string(),
            children,
            ..Default::default()
        }
    }

    fn target_in(
        windows: &[RawElement],
        win_idx: usize,
        pick: impl Fn(&Locator) -> bool,
    ) -> Target {
        let (snap, _) = build_snapshot(PID, APP, windows, SnapshotOptions::default());
        let (id, locator) = snap
            .locators
            .into_iter()
            .find(|(_, l)| l.path.first() == Some(&win_idx) && pick(l))
            .expect("matching locator in snapshot");
        Target {
            element_id: id,
            generation: 1,
            pid: PID,
            app_name: APP.to_string(),
            bundle_id: Some(BUNDLE.to_string()),
            locator,
        }
    }

    fn no_wait() -> FocusPolicy {
        FocusPolicy::no_wait(CancellationToken::new())
    }

    #[test]
    fn unchanged_target_presses_and_types_once() {
        let win = window(
            Some("Draft"),
            Some("file:///tmp/draft.txt"),
            Some(frame(10.0, 20.0)),
            vec![button(Some("Save"), None), field("Body")],
        );
        let btn = target_in(std::slice::from_ref(&win), 0, |l| l.role == "AXButton");
        let txt = target_in(std::slice::from_ref(&win), 0, |l| l.role == "AXTextField");
        let ui = FakeUi::new(
            vec![FakeWindow {
                id: "win-a",
                root: win,
            }],
            Some("Draft"),
        );

        assert_eq!(press(&ui, &btn, &no_wait()), Ok(()));
        assert_eq!(set_value(&ui, &txt, "hello", &no_wait()), Ok(()));
        assert_eq!(*ui.pressed.borrow(), vec![("win-a", vec![0])]);
        assert_eq!(
            *ui.typed.borrow(),
            vec![("win-a", vec![1], "hello".to_string())]
        );
    }

    #[test]
    fn swapped_windows_never_press_or_type_into_the_wrong_window() {
        let win_a = window(
            Some("Untitled"),
            Some("file:///tmp/a.txt"),
            Some(frame(0.0, 0.0)),
            vec![button(Some("Save"), None), field("Body")],
        );
        let win_b = window(
            Some("Untitled"),
            Some("file:///tmp/b.txt"),
            Some(frame(620.0, 0.0)),
            vec![button(Some("Save"), None), field("Body")],
        );
        let snap_windows = [win_a.clone(), win_b.clone()];
        let btn = target_in(&snap_windows, 0, |l| l.role == "AXButton");
        let txt = target_in(&snap_windows, 0, |l| l.role == "AXTextField");

        // Reordered: win-b is now at index 0, win-a moved to index 1.
        let reordered = FakeUi::new(
            vec![
                FakeWindow {
                    id: "win-b",
                    root: win_b.clone(),
                },
                FakeWindow {
                    id: "win-a",
                    root: win_a.clone(),
                },
            ],
            Some("Untitled"),
        );
        assert_eq!(press(&reordered, &btn, &no_wait()), Ok(()));
        assert_eq!(set_value(&reordered, &txt, "only in a", &no_wait()), Ok(()));
        assert_eq!(*reordered.pressed.borrow(), vec![("win-a", vec![0])]);
        assert_eq!(
            *reordered.typed.borrow(),
            vec![("win-a", vec![1], "only in a".to_string())]
        );

        // Swapped and win-a moved (no longer at its snapshotted frame): refuse
        // and send nothing to either window.
        let mut moved_a = win_a;
        moved_a.frame = Some(frame(100.0, 100.0));
        let moved = FakeUi::new(
            vec![
                FakeWindow {
                    id: "win-b",
                    root: win_b,
                },
                FakeWindow {
                    id: "win-a",
                    root: moved_a,
                },
            ],
            Some("Untitled"),
        );
        assert_eq!(press(&moved, &btn, &no_wait()), Err(STALE_MSG.to_string()));
        assert_eq!(
            set_value(&moved, &txt, "nowhere", &no_wait()),
            Err(STALE_MSG.to_string())
        );
        assert!(moved.pressed.borrow().is_empty());
        assert!(moved.typed.borrow().is_empty());
    }

    #[test]
    fn closed_window_with_another_in_its_place_is_stale() {
        let win_a = window(
            Some("Untitled"),
            Some("file:///tmp/a.txt"),
            Some(frame(0.0, 0.0)),
            vec![button(Some("Save"), None), field("Body")],
        );
        let win_b = window(
            Some("Untitled"),
            Some("file:///tmp/b.txt"),
            Some(frame(620.0, 0.0)),
            vec![button(Some("Save"), None), field("Body")],
        );
        let snap_windows = [win_a, win_b.clone()];
        let btn = target_in(&snap_windows, 0, |l| l.role == "AXButton");
        let txt = target_in(&snap_windows, 0, |l| l.role == "AXTextField");

        // win-a closed; win-b now sits at index 0 with the same shape and title.
        let ui = FakeUi::new(
            vec![FakeWindow {
                id: "win-b",
                root: win_b,
            }],
            Some("Untitled"),
        );
        assert_eq!(press(&ui, &btn, &no_wait()), Err(STALE_MSG.to_string()));
        assert_eq!(
            set_value(&ui, &txt, "wrong window", &no_wait()),
            Err(STALE_MSG.to_string())
        );
        assert!(ui.pressed.borrow().is_empty());
        assert!(ui.typed.borrow().is_empty());
    }

    #[test]
    fn twin_windows_with_identical_identity_refuse_and_send_nothing() {
        let make = || {
            window(
                Some("Untitled"),
                None,
                Some(frame(100.0, 100.0)),
                vec![button(Some("Save"), None), field("Body")],
            )
        };
        let snap_windows = [make(), make()];
        let btn = target_in(&snap_windows, 0, |l| l.role == "AXButton");
        let txt = target_in(&snap_windows, 0, |l| l.role == "AXTextField");
        let ui = FakeUi::new(
            vec![
                FakeWindow {
                    id: "win-a",
                    root: make(),
                },
                FakeWindow {
                    id: "win-b",
                    root: make(),
                },
            ],
            Some("Untitled"),
        );
        assert_eq!(
            press(&ui, &btn, &no_wait()),
            Err(TWIN_WINDOWS_MSG.to_string())
        );
        assert_eq!(
            set_value(&ui, &txt, "nope", &no_wait()),
            Err(TWIN_WINDOWS_MSG.to_string())
        );
        assert!(ui.pressed.borrow().is_empty());
        assert!(ui.typed.borrow().is_empty());
    }

    #[test]
    fn window_without_frame_is_never_recognized() {
        let no_frame = window(Some("Doc"), None, None, vec![button(Some("Save"), None)]);
        let t = target_in(std::slice::from_ref(&no_frame), 0, |l| l.role == "AXButton");
        assert!(!is_still(&t.locator, &WindowIdentity::of(&no_frame), None));
        let ui = FakeUi::new(
            vec![FakeWindow {
                id: "win-a",
                root: no_frame,
            }],
            Some("Doc"),
        );
        assert_eq!(press(&ui, &t, &no_wait()), Err(STALE_MSG.to_string()));
        assert!(ui.pressed.borrow().is_empty());

        // Frame present at snapshot, absent live: also refused.
        let with_frame = window(
            Some("Doc"),
            None,
            Some(frame(0.0, 0.0)),
            vec![button(Some("Save"), None)],
        );
        let t2 = target_in(std::slice::from_ref(&with_frame), 0, |l| {
            l.role == "AXButton"
        });
        let missing_now = WindowIdentity {
            title: Some("Doc".to_string()),
            document: None,
            frame: None,
        };
        assert!(!is_still(&t2.locator, &missing_now, None));
    }

    #[test]
    fn icon_button_description_change_is_stale() {
        let snap_win = window(
            Some("Editor"),
            None,
            Some(frame(0.0, 0.0)),
            vec![button(None, Some("Bold")), button(None, None)],
        );
        let bold = target_in(std::slice::from_ref(&snap_win), 0, |l| {
            l.description.as_deref() == Some("Bold")
        });
        let bare = target_in(std::slice::from_ref(&snap_win), 0, |l| {
            l.role == "AXButton" && l.description.is_none()
        });

        // Description changed to another harmless label, and missing -> present.
        let live_win = window(
            Some("Editor"),
            None,
            Some(frame(0.0, 0.0)),
            vec![button(None, Some("Italic")), button(None, Some("Bold"))],
        );
        let ui = FakeUi::new(
            vec![FakeWindow {
                id: "win-a",
                root: live_win,
            }],
            Some("Editor"),
        );
        assert_eq!(press(&ui, &bold, &no_wait()), Err(STALE_MSG.to_string()));
        assert_eq!(press(&ui, &bare, &no_wait()), Err(STALE_MSG.to_string()));

        // Present -> missing description is also a change.
        let stripped = window(
            Some("Editor"),
            None,
            Some(frame(0.0, 0.0)),
            vec![button(None, None)],
        );
        assert!(!is_still(
            &bold.locator,
            &WindowIdentity::of(&stripped),
            Some(&stripped.children[0])
        ));
        assert!(ui.pressed.borrow().is_empty());
    }

    #[test]
    fn subrole_and_title_presence_changes_are_stale() {
        let mut close = button(None, Some("Close"));
        close.subrole = Some("AXCloseButton".to_string());
        let plain = button(None, Some("Bold"));
        let snap_win = window(
            Some("Editor"),
            None,
            Some(frame(0.0, 0.0)),
            vec![close, plain],
        );
        let t_close = target_in(std::slice::from_ref(&snap_win), 0, |l| {
            l.description.as_deref() == Some("Close")
        });
        let t_plain = target_in(std::slice::from_ref(&snap_win), 0, |l| {
            l.description.as_deref() == Some("Bold")
        });

        let mut changed_subrole = button(None, Some("Close"));
        changed_subrole.subrole = Some("AXMinimizeButton".to_string());
        let gained_title = button(Some("Bold"), Some("Bold"));
        let live_win = window(
            Some("Editor"),
            None,
            Some(frame(0.0, 0.0)),
            vec![changed_subrole, gained_title],
        );
        let ui = FakeUi::new(
            vec![FakeWindow {
                id: "win-a",
                root: live_win,
            }],
            Some("Editor"),
        );
        assert_eq!(press(&ui, &t_close, &no_wait()), Err(STALE_MSG.to_string()));
        assert_eq!(press(&ui, &t_plain, &no_wait()), Err(STALE_MSG.to_string()));
        // Subrole absent then, present now: also a change.
        let mut gained_subrole = button(None, Some("Bold"));
        gained_subrole.subrole = Some("AXCloseButton".to_string());
        assert!(!is_still(
            &t_plain.locator,
            &WindowIdentity::of(&snap_win),
            Some(&gained_subrole)
        ));
        assert!(ui.pressed.borrow().is_empty());
    }

    #[test]
    fn harmless_control_that_became_consequential_is_refused_as_unjudged() {
        let snap_win = window(
            Some("Files"),
            None,
            Some(frame(0.0, 0.0)),
            vec![
                button(Some("Bold"), None),
                sheet("Settings", vec![button(Some("OK"), None)]),
                field("Name"),
            ],
        );
        let t_btn = target_in(std::slice::from_ref(&snap_win), 0, |l| {
            l.title.as_deref() == Some("Bold")
        });
        let t_ok = target_in(std::slice::from_ref(&snap_win), 0, |l| {
            l.title.as_deref() == Some("OK")
        });
        let t_field = target_in(std::slice::from_ref(&snap_win), 0, |l| {
            l.role == "AXTextField"
        });

        let live_win = window(
            Some("Files"),
            None,
            Some(frame(0.0, 0.0)),
            vec![
                button(Some("Delete"), None),
                sheet("Delete 3 files?", vec![button(Some("OK"), None)]),
                field("Confirm deletion"),
            ],
        );
        let ui = FakeUi::new(
            vec![FakeWindow {
                id: "win-a",
                root: live_win,
            }],
            Some("Files"),
        );

        let err_btn = press(&ui, &t_btn, &no_wait()).unwrap_err();
        assert!(err_btn.starts_with("desktop_gate_unjudged:"), "{err_btn}");
        assert!(err_btn.contains("desktop_delete"), "{err_btn}");

        let err_ok = press(&ui, &t_ok, &no_wait()).unwrap_err();
        assert!(err_ok.starts_with("desktop_gate_unjudged:"), "{err_ok}");
        assert!(err_ok.contains("desktop_delete"), "{err_ok}");

        let err_field = set_value(&ui, &t_field, "DELETE", &no_wait()).unwrap_err();
        assert!(
            err_field.starts_with("desktop_gate_unjudged:"),
            "{err_field}"
        );
        assert!(ui.pressed.borrow().is_empty());
        assert!(ui.typed.borrow().is_empty());
    }

    #[test]
    fn consequential_sheet_question_change_is_stale_while_progress_cancel_works() {
        let snap_del = window(
            Some("Files"),
            None,
            Some(frame(0.0, 0.0)),
            vec![sheet("Delete 3 files?", vec![button(Some("OK"), None)])],
        );
        let t_ok = target_in(std::slice::from_ref(&snap_del), 0, |l| {
            l.title.as_deref() == Some("OK")
        });
        // Same risk class (delete), different question: stale.
        let other_del = window(
            Some("Files"),
            None,
            Some(frame(0.0, 0.0)),
            vec![sheet("Delete 50 files?", vec![button(Some("OK"), None)])],
        );
        let ui_del = FakeUi::new(
            vec![FakeWindow {
                id: "win-a",
                root: other_del,
            }],
            Some("Files"),
        );
        assert_eq!(
            press(&ui_del, &t_ok, &no_wait()),
            Err(STALE_MSG.to_string())
        );
        assert!(ui_del.pressed.borrow().is_empty());

        // Consequential sheet replaced by a different, unclassified question: also stale.
        let other_q = window(
            Some("Files"),
            None,
            Some(frame(0.0, 0.0)),
            vec![sheet("Format disk?", vec![button(Some("OK"), None)])],
        );
        let ui_q = FakeUi::new(
            vec![FakeWindow {
                id: "win-a",
                root: other_q,
            }],
            Some("Files"),
        );
        assert_eq!(press(&ui_q, &t_ok, &no_wait()), Err(STALE_MSG.to_string()));
        assert!(ui_q.pressed.borrow().is_empty());

        // Harmless Cancel inside a changing progress sheet still works.
        let snap_prog = window(
            Some("Files"),
            None,
            Some(frame(0.0, 0.0)),
            vec![sheet(
                "Exporting 1 of 3…",
                vec![button(Some("Cancel"), None)],
            )],
        );
        let t_cancel = target_in(std::slice::from_ref(&snap_prog), 0, |l| {
            l.title.as_deref() == Some("Cancel")
        });
        let live_prog = window(
            Some("Files"),
            None,
            Some(frame(0.0, 0.0)),
            vec![sheet(
                "Exporting 2 of 3…",
                vec![button(Some("Cancel"), None)],
            )],
        );
        let ui_prog = FakeUi::new(
            vec![FakeWindow {
                id: "win-a",
                root: live_prog,
            }],
            Some("Files"),
        );
        assert_eq!(press(&ui_prog, &t_cancel, &no_wait()), Ok(()));
        assert_eq!(*ui_prog.pressed.borrow(), vec![("win-a", vec![0, 1])]);
    }

    #[test]
    fn secure_field_is_refused_for_typing() {
        let snap_win = window(
            Some("Login"),
            None,
            Some(frame(0.0, 0.0)),
            vec![field("Account"), field("Code")],
        );
        let t_subrole = target_in(std::slice::from_ref(&snap_win), 0, |l| {
            l.title.as_deref() == Some("Account")
        });
        let t_role = target_in(std::slice::from_ref(&snap_win), 0, |l| {
            l.title.as_deref() == Some("Code")
        });

        let mut pw_subrole = field("Account");
        pw_subrole.subrole = Some("AXSecureTextField".to_string());
        let mut pw_role = field("Code");
        pw_role.role = "AXSecureTextField".to_string();
        let live_win = window(
            Some("Login"),
            None,
            Some(frame(0.0, 0.0)),
            vec![pw_subrole, pw_role],
        );
        let ui = FakeUi::new(
            vec![FakeWindow {
                id: "win-a",
                root: live_win,
            }],
            Some("Login"),
        );
        let e1 = set_value(&ui, &t_subrole, "hunter2", &no_wait()).unwrap_err();
        let e2 = set_value(&ui, &t_role, "1234", &no_wait()).unwrap_err();
        assert!(e1.contains("secure (password)"), "{e1}");
        assert!(e2.contains("secure (password)"), "{e2}");
        assert!(ui.typed.borrow().is_empty());
    }
}
