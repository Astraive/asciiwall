//! The layer tree a stylesheet is matched against.
//!
//! The scene definition (TypeScript, SDK-006/SDK-007) declares the layers: each has an id, a
//! layer type, classes and an optional parent group; overlay layers contain widget boxes, text
//! and clock widgets. Selectors match these elements; the compiled rules name the scene node
//! (and widget) they style.

use ascii_program::ir::Ident;

/// Largest accepted element count (layers plus widgets).
pub const MAX_ELEMENTS: usize = 1_024;
/// Largest class count of one element.
pub const MAX_CLASSES: usize = 16;

/// Element types: the layer types of the scene definition and the overlay widget types.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ElementKind {
    /// `field(...)`: a `program-field` node.
    Field,
    /// `particles(...)`: a `particle-system` node.
    Particles,
    /// `overlay(...)`: an `overlay-layout` node.
    Overlay,
    /// `builtin(...)`: an existing registry node.
    Builtin,
    /// `group(...)`: a composite subtree.
    Group,
    /// An overlay box widget.
    Box,
    /// An overlay text widget.
    Text,
    /// An overlay clock widget.
    Clock,
}

impl ElementKind {
    pub const ALL: [Self; 8] = [
        Self::Field,
        Self::Particles,
        Self::Overlay,
        Self::Builtin,
        Self::Group,
        Self::Box,
        Self::Text,
        Self::Clock,
    ];

    /// The type-selector name.
    #[must_use]
    pub const fn selector(self) -> &'static str {
        match self {
            Self::Field => "field",
            Self::Particles => "particles",
            Self::Overlay => "overlay",
            Self::Builtin => "builtin",
            Self::Group => "group",
            Self::Box => "box",
            Self::Text => "text",
            Self::Clock => "clock",
        }
    }

    #[must_use]
    pub fn from_selector(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.selector() == name)
    }

    /// Whether this is an overlay widget rather than a scene layer.
    #[must_use]
    pub const fn is_widget(self) -> bool {
        matches!(self, Self::Box | Self::Text | Self::Clock)
    }
}

/// One element of the tree.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Element {
    pub id: Ident,
    pub kind: ElementKind,
    pub classes: Vec<Ident>,
    pub parent: Option<usize>,
}

/// Why an element could not be added.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TreeError {
    InvalidId(String),
    InvalidClass(String),
    DuplicateId(String),
    TooManyElements,
    TooManyClasses,
    /// Layers nest only in groups; widgets only in overlays and boxes.
    InvalidParent(String),
}

/// The layer tree: elements in insertion (pre-)order; parents precede their children.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LayerTree {
    elements: Vec<Element>,
}

impl LayerTree {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds an element and returns its index.
    ///
    /// # Errors
    ///
    /// Invalid identifiers or classes, a layer id repeated among layers (or a widget id repeated
    /// within its overlay), too many elements or classes, or an invalid parent.
    pub fn add(
        &mut self,
        id: &str,
        kind: ElementKind,
        classes: &[&str],
        parent: Option<usize>,
    ) -> Result<usize, TreeError> {
        if self.elements.len() >= MAX_ELEMENTS {
            return Err(TreeError::TooManyElements);
        }
        if classes.len() > MAX_CLASSES {
            return Err(TreeError::TooManyClasses);
        }
        let ident = Ident::new(id).ok_or_else(|| TreeError::InvalidId(id.to_owned()))?;
        let classes = classes
            .iter()
            .map(|class| Ident::new(class).ok_or_else(|| TreeError::InvalidClass((*class).into())))
            .collect::<Result<Vec<_>, _>>()?;
        match (
            kind.is_widget(),
            parent.map(|index| self.elements.get(index)),
        ) {
            (_, Some(None)) => return Err(TreeError::InvalidParent(id.to_owned())),
            (false, Some(Some(parent))) if parent.kind != ElementKind::Group => {
                return Err(TreeError::InvalidParent(id.to_owned()));
            }
            (true, None) => return Err(TreeError::InvalidParent(id.to_owned())),
            (true, Some(Some(parent)))
                if !matches!(parent.kind, ElementKind::Overlay | ElementKind::Box) =>
            {
                return Err(TreeError::InvalidParent(id.to_owned()));
            }
            _ => {}
        }
        let scope = |index: usize| -> Option<usize> {
            let element = &self.elements[index];
            element
                .kind
                .is_widget()
                .then(|| self.overlay_of(index))
                .flatten()
        };
        let new_scope = if kind.is_widget() {
            parent.and_then(|index| {
                if self.elements[index].kind == ElementKind::Overlay {
                    Some(index)
                } else {
                    self.overlay_of(index)
                }
            })
        } else {
            None
        };
        if (0..self.elements.len())
            .any(|index| self.elements[index].id == ident && scope(index) == new_scope)
        {
            return Err(TreeError::DuplicateId(id.to_owned()));
        }
        self.elements.push(Element {
            id: ident,
            kind,
            classes,
            parent,
        });
        Ok(self.elements.len() - 1)
    }

    #[must_use]
    pub fn elements(&self) -> &[Element] {
        &self.elements
    }

    #[must_use]
    pub fn get(&self, index: usize) -> Option<&Element> {
        self.elements.get(index)
    }

    /// The overlay layer that contains widget `index`.
    #[must_use]
    pub fn overlay_of(&self, index: usize) -> Option<usize> {
        let mut current = self.elements.get(index)?.parent;
        while let Some(parent) = current {
            if self.elements[parent].kind == ElementKind::Overlay {
                return Some(parent);
            }
            current = self.elements[parent].parent;
        }
        None
    }

    /// Strict ancestors of `index`, nearest first.
    pub fn ancestors(&self, index: usize) -> impl Iterator<Item = usize> + '_ {
        std::iter::successors(self.elements.get(index).and_then(|e| e.parent), |parent| {
            self.elements[*parent].parent
        })
    }

    /// Finds a scene layer (not a widget) by id.
    #[must_use]
    pub fn layer(&self, id: &str) -> Option<usize> {
        self.elements
            .iter()
            .position(|element| !element.kind.is_widget() && element.id.as_str() == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_shape_is_validated() {
        let mut tree = LayerTree::new();
        let group = tree.add("g", ElementKind::Group, &["a"], None).unwrap();
        let hud = tree
            .add("hud", ElementKind::Overlay, &[], Some(group))
            .unwrap();
        let panel = tree.add("panel", ElementKind::Box, &[], Some(hud)).unwrap();
        let clock = tree
            .add("clock", ElementKind::Clock, &[], Some(panel))
            .unwrap();
        assert_eq!(tree.overlay_of(clock), Some(hud));
        assert_eq!(
            tree.ancestors(clock).collect::<Vec<_>>(),
            vec![panel, hud, group]
        );
        assert_eq!(tree.layer("hud"), Some(hud));
        assert_eq!(
            tree.add("x", ElementKind::Field, &[], Some(hud)),
            Err(TreeError::InvalidParent("x".into()))
        );
        assert_eq!(
            tree.add("w", ElementKind::Text, &[], None),
            Err(TreeError::InvalidParent("w".into()))
        );
        assert_eq!(
            tree.add("g", ElementKind::Field, &[], None),
            Err(TreeError::DuplicateId("g".into()))
        );
        // A widget may share an id with a layer: it is scoped to its overlay.
        assert!(tree.add("g", ElementKind::Text, &[], Some(hud)).is_ok());
        assert_eq!(
            tree.add("Bad", ElementKind::Field, &[], None),
            Err(TreeError::InvalidId("Bad".into()))
        );
    }
}
