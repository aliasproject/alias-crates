//! A description of what's on screen: roles, labels, bounds, focus and
//! state. Built only when something asks for it, so it costs nothing idle.

use crate::geometry::Rect;

/// What a node is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Window,
    /// A navigation area, like a sidebar.
    Navigation,
    /// The main area.
    Main,
    Heading,
    /// Static text: captions, hints, the empty state's line.
    Text,
    Button,
    /// A list.
    List,
    /// One thing in a list.
    ListItem,
    /// A modal prompt: the first-connect approval.
    Dialog,
    /// A live status: the "Automation connected" badge.
    Status,
    /// A text field. Its label is its name, its `value` what's typed in
    /// it.
    TextField,
    /// A password field. Always `secret`: no `value`, only where its caret
    /// and selection are among its marks.
    PasswordField,
    /// A check box: `checked` says whether it's ticked.
    CheckBox,
    /// A remote desktop's picture: keys and the pointer go to the remote
    /// machine while it has focus.
    RemoteDesktop,
}

/// One thing on screen.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub role: Role,
    pub label: String,
    /// Logical pixels from the window's top left, before any scroll clip.
    pub bounds: Rect,
    /// Whether any of it is inside the window and its scroll area.
    pub visible: bool,
    pub focusable: bool,
    /// Has keyboard focus (whether or not the ring is showing).
    pub focused: bool,
    /// The page the app is on (its entry in the navigation).
    pub current: bool,
    /// The action it runs, by name, and its argument.
    pub action: Option<(&'static str, Option<usize>)>,
    /// Whether that action can run yet (`ActionInfo::available`).
    pub enabled: bool,
    /// Index of the parent node; the window has none.
    pub parent: Option<usize>,
    /// Answers hardware input only: automation can't press it
    /// (`input::Origin`).
    pub hardware_only: bool,
    /// Its text is a secret (a password field): blank in what automation
    /// reads (`ScreenTree::redacted`).
    pub secret: bool,
    /// A text field's text. Never a password field's: it has none here,
    /// and `redacted` blanks a secret node's anyway.
    pub value: Option<String>,
    /// A focused text field's caret, in characters from the start (0 is
    /// before the first). A password field's too: a place among its
    /// marks, not its text.
    pub caret: Option<usize>,
    /// A focused text field's selection, start and end in characters,
    /// when there is one. The caret is at one end.
    pub selection: Option<(usize, usize)>,
    /// Whether a check box is ticked; None for anything else.
    pub checked: Option<bool>,
}

impl Node {
    /// A node with nothing set but its role, label, bounds and parent.
    pub fn new(role: Role, label: String, bounds: Rect, parent: Option<usize>) -> Self {
        Node {
            role,
            label,
            bounds,
            visible: true,
            focusable: false,
            focused: false,
            current: false,
            action: None,
            enabled: true,
            parent,
            hardware_only: false,
            secret: false,
            value: None,
            caret: None,
            selection: None,
            checked: None,
        }
    }
}

/// Everything on screen, parents before their children.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScreenTree {
    pub nodes: Vec<Node>,
}

impl ScreenTree {
    /// The node with keyboard focus.
    pub fn focused(&self) -> Option<&Node> {
        self.nodes.iter().find(|n| n.focused)
    }

    /// The first node labelled `label`.
    pub fn find(&self, label: &str) -> Option<&Node> {
        self.nodes.iter().find(|n| n.label == label)
    }

    /// The tree as automation may read it: every secret node's text is
    /// blank. The one way a tree leaves the app (`automation::protocol`),
    /// so no reader sees a password.
    pub fn redacted(&self) -> ScreenTree {
        let mut t = self.clone();
        for n in &mut t.nodes {
            if n.secret || n.role == Role::PasswordField {
                n.label.clear();
                n.value = None;
            }
        }
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A password never leaves in the tree, as a label or a value.
    #[test]
    fn secrets_are_blank_when_read() {
        let mut field = Node::new(
            Role::PasswordField,
            "hunter2".into(),
            Rect::new(0.0, 0.0, 10.0, 10.0),
            None,
        );
        field.value = Some("hunter2".into());
        field.caret = Some(7);
        let mut marked = Node::new(Role::Text, "s3cret".into(), Rect::default(), None);
        marked.secret = true;
        marked.value = Some("s3cret".into());
        field.focusable = true;
        let plain = Node::new(Role::Text, "Hosts".into(), Rect::default(), None);
        let tree = ScreenTree {
            nodes: vec![field, marked, plain],
        };
        let read = tree.redacted();
        assert_eq!(read.nodes[0].label, "");
        assert_eq!(read.nodes[0].value, None);
        assert_eq!(read.nodes[0].caret, Some(7), "a place, not text");
        assert_eq!(read.nodes[1].label, "");
        assert_eq!(read.nodes[1].value, None);
        assert_eq!(read.nodes[2].label, "Hosts");
        let wire = crate::protocol::tree(None, &tree);
        assert!(!wire.contains("hunter2") && !wire.contains("s3cret"));
    }
}
