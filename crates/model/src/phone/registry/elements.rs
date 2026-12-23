use super::{PhoneId, Phones};
use crate::phone_tree::{PhoneNode, PhoneTree};
use crate::tree::{MAX_ELEMENTS, Scope, TreeSnapshot};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElementError {
    NoTree,
    Missing(usize),
    InvalidRoot(usize),
    Stale(usize),
    Superseded,
}

#[derive(Debug)]
pub struct TreeRead {
    id: PhoneId,
    order: u64,
}

#[derive(Debug)]
pub struct PhoneInput {
    id: PhoneId,
    order: u64,
}

#[derive(Debug, Default)]
pub(super) struct Elements {
    order: u64,
    published: u64,
    changed: u64,
    issued: usize,
    /// Inputs the device still runs.
    sending: usize,
    tree: Option<PhoneTree>,
}

impl Elements {
    fn change(&mut self) {
        self.order += 1;
        self.changed = self.order;
    }

    pub(super) fn clear(&mut self) {
        self.change();
        self.tree = None;
    }

    fn missing(&self, number: usize, error: ElementError) -> ElementError {
        if (1..=self.issued).contains(&number) {
            ElementError::Stale(number)
        } else {
            error
        }
    }
}

impl Phones {
    /// Starts before the device dump. A published dump retires older reads.
    pub fn begin_tree_read(&mut self, id: &str) -> Option<TreeRead> {
        let phone = self.get(id)?;
        if !phone.is_live() || !phone.info.available {
            return None;
        }
        let view = self.elements.get_mut(id)?;
        view.order += 1;
        Some(TreeRead {
            id: id.into(),
            order: view.order,
        })
    }

    /// Publish the full dump, then render the requested part with the same
    /// numbers. A missing root fails the reply, not the publication.
    pub fn publish_tree(
        &mut self,
        read: TreeRead,
        mut tree: PhoneTree,
        scope: Scope,
    ) -> Result<TreeSnapshot, ElementError> {
        let TreeRead { id, order } = read;
        let view = self.elements.get_mut(&id).ok_or(ElementError::Superseded)?;
        if view.sending > 0 || order <= view.published.max(view.changed) {
            return Err(ElementError::Superseded);
        }
        view.issued = tree.renumber(view.tree.as_ref(), view.issued);
        view.published = order;
        view.tree
            .insert(tree)
            .format_snapshot(scope.root, scope.max_depth, MAX_ELEMENTS)
            .map_err(|_| {
                let root = scope.root.unwrap_or_default();
                view.missing(root, ElementError::InvalidRoot(root))
            })
    }

    /// The root scopes the reply only. A target elsewhere in the dump is valid.
    pub fn resolve_element(
        &self,
        id: &str,
        root: Option<usize>,
        number: usize,
    ) -> Result<&PhoneNode, ElementError> {
        let view = self.elements.get(id).ok_or(ElementError::NoTree)?;
        if view.tree.is_none() && view.issued == 0 {
            return Err(ElementError::NoTree);
        }
        let tree = view.tree.as_ref().filter(|_| view.published > view.changed);
        if let Some(n) = root
            && tree.and_then(|t| t.find(n)).is_none()
        {
            return Err(view.missing(n, ElementError::InvalidRoot(n)));
        }
        tree.and_then(|t| t.find(number))
            .ok_or_else(|| view.missing(number, ElementError::Missing(number)))
    }

    /// Revokes old targets before dispatch, retaining the dump so an
    /// identical one after the input keeps its numbers.
    pub fn begin_input(&mut self, id: &str) -> Option<PhoneInput> {
        let phone = self.get(id)?;
        if !phone.is_live() || phone.takeover || !phone.info.available {
            return None;
        }
        let view = self.elements.get_mut(id)?;
        view.change();
        view.sending += 1;
        Some(PhoneInput {
            id: id.into(),
            order: view.changed,
        })
    }

    pub fn can_continue_input(&self, input: &PhoneInput) -> bool {
        self.elements
            .get(&input.id)
            .is_some_and(|v| v.changed == input.order)
    }

    /// A dump started during device I/O may still show the view before delivery.
    pub fn finish_input(&mut self, input: &mut PhoneInput) {
        if let Some(view) = self.elements.get_mut(&input.id) {
            let current = view.changed == input.order;
            view.sending = view.sending.saturating_sub(1);
            view.change();
            if current {
                input.order = view.changed;
            }
        }
    }
}
