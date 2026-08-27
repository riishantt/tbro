//! Stable identifiers.
//!
//! Every id is a plain newtype over an integer so the model stays cheap to clone and
//! trivially serializable for the offline store. Ids are stable *within* a `Document`
//! only; they are re-minted on every parse and must never be persisted as cross-document
//! references.

use serde::{Deserialize, Serialize};

macro_rules! id_newtype {
    ($(#[$m:meta])* $name:ident, $inner:ty) => {
        $(#[$m])*
        #[derive(
            Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(pub $inner);

        impl $name {
            #[must_use]
            pub const fn get(self) -> $inner {
                self.0
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "{}", self.0)
            }
        }
    };
}

id_newtype!(
    /// Identifies a node inside one document's reading-order tree.
    ///
    /// Used as the scroll anchor for back-navigation: line numbers shift on resize,
    /// node ids do not.
    NodeId, u64
);
id_newtype!(/// Identifies a form within a document.
    FormId, u32);
id_newtype!(/// Identifies a field within a document (unique across all forms).
    FieldId, u32);
id_newtype!(/// Identifies a link within a document.
    LinkId, u32);
id_newtype!(/// Identifies a document instance within a running session.
    DocId, u64);
id_newtype!(/// Identifies a tab within a running session.
    TabId, u64);

/// Monotonic id source used while building a document.
///
/// Deliberately not `Copy`: a builder owns exactly one, which is how ids stay unique.
#[derive(Debug, Default)]
pub struct IdGen {
    node: u64,
    form: u32,
    field: u32,
    link: u32,
}

impl IdGen {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn node(&mut self) -> NodeId {
        let id = NodeId(self.node);
        self.node += 1;
        id
    }

    pub fn form(&mut self) -> FormId {
        let id = FormId(self.form);
        self.form += 1;
        id
    }

    pub fn field(&mut self) -> FieldId {
        let id = FieldId(self.field);
        self.field += 1;
        id
    }

    pub fn link(&mut self) -> LinkId {
        let id = LinkId(self.link);
        self.link += 1;
        id
    }

    /// Number of nodes minted so far. Used by resource guards.
    #[must_use]
    pub const fn node_count(&self) -> u64 {
        self.node
    }
}

/// Process-wide document id source.
pub fn next_doc_id() -> DocId {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    DocId(NEXT.fetch_add(1, Ordering::Relaxed))
}

/// Process-wide tab id source.
pub fn next_tab_id() -> TabId {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    TabId(NEXT.fetch_add(1, Ordering::Relaxed))
}
