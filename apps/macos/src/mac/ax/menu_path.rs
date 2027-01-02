//! An app's menu bar as it is now: where an item sits in it, and which
//! item a `MenuPath` step stands for after the app rebuilt its menus.

use super::Element;
use super::actions::{element_at_in, on_screen_at};
use super::ffi::{
    application, pid_of, same, try_attribute, try_element_attribute, try_elements_attribute,
    try_string_attribute,
};
use super::window::try_frame;
use crate::model::Rect;
use agent_screen_model::menu_press::{
    MenuPath, MenuStep, MenuWalkStep, Miss, OpenMenus, is_open, menu_item_walk_step,
};
use objc2_application_services::{AXError, AXUIElement};
use objc2_core_foundation::CFBoolean;

/// Where a menu item sits. Only a role the app named says `Elsewhere`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MenuPlace {
    /// In the menu bar of the app with this pid.
    InBar(i32, MenuPath),
    /// In a context or pop-up menu or under a status item, or no menu item.
    Elsewhere,
    /// The item left its app's menus, as when the app rebuilt them.
    Stale,
    /// The app gave no answer, so its place is unknown.
    Unanswered,
}

impl MenuPlace {
    /// What a failed read says about the element's place.
    pub(crate) fn unread(error: AXError) -> Self {
        if error == AXError::InvalidUIElement {
            Self::Stale
        } else {
            Self::Unanswered
        }
    }
}

/// The accessibility reads that place a menu item in its app.
pub(super) trait MenuReads {
    type Node;
    fn text(&self, node: &Self::Node, name: &str) -> Result<Option<String>, AXError>;
    /// The role, None when the app names none.
    fn role(&self, node: &Self::Node) -> Result<Option<String>, AXError> {
        Ok(self.text(node, "AXRole")?.filter(|role| !role.is_empty()))
    }
    fn parent(&self, node: &Self::Node) -> Result<Option<Self::Node>, AXError>;
    fn children(&self, node: &Self::Node) -> Result<Vec<Self::Node>, AXError>;
    /// The app's `AXMenuBar` or `AXExtrasMenuBar` now.
    fn bar(&self, name: &str) -> Result<Option<Self::Node>, AXError>;
    fn same(&self, a: &Self::Node, b: &Self::Node) -> bool;
}

struct AppMenus(i32);

impl MenuReads for AppMenus {
    type Node = Element;

    fn text(&self, node: &Element, name: &str) -> Result<Option<String>, AXError> {
        try_string_attribute(node, name)
    }

    fn parent(&self, node: &Element) -> Result<Option<Element>, AXError> {
        try_element_attribute(node, "AXParent")
    }

    fn children(&self, node: &Element) -> Result<Vec<Element>, AXError> {
        try_elements_attribute(node, "AXChildren")
    }

    fn bar(&self, name: &str) -> Result<Option<Element>, AXError> {
        try_element_attribute(&application(self.0), name)
    }

    fn same(&self, a: &Element, b: &Element) -> bool {
        same(a, b)
    }
}

/// Where `item` sits now, read from it up to its menu bar.
pub(crate) fn menu_place(item: &Element) -> MenuPlace {
    let Some(pid) = pid_of(item) else {
        return MenuPlace::Stale;
    };
    place_item(&AppMenus(pid), pid, item.clone()).unwrap_or_else(MenuPlace::unread)
}

pub(super) fn place_item<R: MenuReads>(
    app: &R,
    pid: i32,
    item: R::Node,
) -> Result<MenuPlace, AXError> {
    const MAX_LEVELS: usize = 8;
    let mut levels = Vec::new();
    let mut node = item;
    loop {
        if levels.len() == MAX_LEVELS {
            return Ok(MenuPlace::Stale);
        }
        let title = match app.role(&node)?.as_deref() {
            Some("AXMenuItem") => false,
            Some("AXMenuBarItem") => true,
            Some(_) => return Ok(MenuPlace::Elsewhere),
            None => return Ok(MenuPlace::Unanswered),
        };
        let Some(parent) = app.parent(&node)? else {
            return Ok(MenuPlace::Stale);
        };
        if title {
            let is = |name| -> Result<bool, AXError> {
                Ok(app.bar(name)?.is_some_and(|bar| app.same(&bar, &parent)))
            };
            if !is("AXMenuBar")? {
                let status_item = is("AXExtrasMenuBar")?;
                return Ok(if status_item {
                    MenuPlace::Elsewhere
                } else {
                    MenuPlace::Stale
                });
            }
            levels.push((parent, node));
            break;
        }
        match app.role(&parent)?.as_deref() {
            Some("AXMenu") => {}
            Some(_) => return Ok(MenuPlace::Elsewhere),
            None => return Ok(MenuPlace::Unanswered),
        }
        let Some(opener) = app.parent(&parent)? else {
            return Ok(MenuPlace::Stale);
        };
        levels.push((parent, node));
        node = opener;
    }
    let mut steps = Vec::with_capacity(levels.len());
    for (parent, node) in levels.iter().rev() {
        let siblings = app.children(parent)?;
        let index = siblings.iter().position(|s| app.same(s, node));
        let titles = siblings
            .iter()
            .map(|s| Ok(app.text(s, "AXTitle")?.unwrap_or_default()))
            .collect::<Result<Vec<_>, AXError>>()?;
        let Some(step) = index.and_then(|index| MenuStep::new(titles, index)) else {
            return Ok(MenuPlace::Stale);
        };
        steps.push(step);
    }
    let apple_menu = steps.first().is_some_and(|title| title.index() == 0);
    Ok(MenuPath::new(apple_menu, steps)
        .map_or(MenuPlace::Elsewhere, |path| MenuPlace::InBar(pid, path)))
}

/// Why a live menu gave no item for a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuLookupError {
    /// The menu has `siblings` items, none of them the step's for sure.
    Missed { miss: Miss, siblings: usize },
    /// The app gave no answer, or rebuilt the menu during the read.
    Unanswered,
}

impl From<AXError> for MenuLookupError {
    fn from(_: AXError) -> Self {
        Self::Unanswered
    }
}

/// A step's item in the live menu, good for reads made at once. Apps
/// replace their menus' elements at any time.
pub(crate) struct MenuChild {
    pub element: Element,
    pub index: usize,
    pub siblings: usize,
}

/// The menu bar `pid` has now.
pub(crate) fn menu_bar(pid: i32) -> Result<Element, MenuLookupError> {
    try_element_attribute(&application(pid), "AXMenuBar")?.ok_or(MenuLookupError::Unanswered)
}

/// The item of `parent`, a menu or menu bar, that `step` stands for now.
pub(crate) fn menu_child(
    parent: &AXUIElement,
    step: &MenuStep,
) -> Result<MenuChild, MenuLookupError> {
    let mut live = try_elements_attribute(parent, "AXChildren")?;
    let titles = live
        .iter()
        .map(|e| Ok(try_string_attribute(e, "AXTitle")?.unwrap_or_default()))
        .collect::<Result<Vec<_>, AXError>>()?;
    let siblings = live.len();
    let index = step
        .find(&titles)
        .map_err(|miss| MenuLookupError::Missed { miss, siblings })?;
    Ok(MenuChild {
        element: live.swap_remove(index),
        index,
        siblings,
    })
}

/// The menu a menu bar title or an item opens. None for one that opens
/// none.
pub(crate) fn submenu(element: &AXUIElement) -> Result<Option<Element>, MenuLookupError> {
    Ok(try_submenu(element)?)
}

fn try_submenu(element: &AXUIElement) -> Result<Option<Element>, AXError> {
    let children = match try_elements_attribute(element, "AXChildren") {
        Err(AXError::AttributeUnsupported) => return Ok(None),
        children => children?,
    };
    for child in children {
        match try_string_attribute(&child, "AXRole")?.as_deref() {
            Some("AXMenu") => return Ok(Some(child)),
            Some(_) => {}
            None => return Err(AXError::NoValue),
        }
    }
    Ok(None)
}

/// The frame of a menu or menu item, None when it has none.
pub(crate) fn menu_frame(element: &AXUIElement) -> Result<Option<Rect>, MenuLookupError> {
    Ok(try_frame(element)?)
}

/// Every open menu of `pid`'s menu bar, whichever display it is on.
pub(crate) fn open_menus(pid: i32) -> OpenMenus<(Element, Rect)> {
    let mut open = Vec::new();
    let read = read_open_menus(pid, &mut open);
    OpenMenus {
        open,
        unread: read.is_err(),
    }
}

fn read_open_menus(pid: i32, open: &mut Vec<(Element, Rect)>) -> Result<(), AXError> {
    let bar = try_element_attribute(&application(pid), "AXMenuBar")?.ok_or(AXError::NoValue)?;
    let mut read = Ok(());
    for title in try_elements_attribute(&bar, "AXChildren")? {
        let menu = try_submenu(&title).and_then(|menu| {
            let Some(menu) = menu else { return Ok(None) };
            Ok(try_frame(&menu)?.map(|frame| (menu, frame)))
        });
        match menu {
            Ok(Some((menu, frame))) if is_open(frame) => open.push((menu, frame)),
            Ok(_) => {}
            // Each further read of an app that hangs waits out its own timeout.
            Err(AXError::CannotComplete) => return Err(AXError::CannotComplete),
            Err(error) => read = Err(error),
        }
    }
    read
}

/// Whether a menu item can be chosen now. An item that doesn't say can.
pub(crate) fn menu_item_enabled(item: &AXUIElement) -> Result<bool, MenuLookupError> {
    Ok(try_attribute(item, "AXEnabled")?
        .and_then(|v| v.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool))
        .unwrap_or(true))
}

/// Whether the screen shows `pid`'s menu item `title` at the global point
/// `at`.
pub(crate) fn menu_item_shown_at(pid: i32, at: (f64, f64), title: &str) -> bool {
    names_item(&AppMenus(pid), pid, title, on_screen_at(at), || {
        element_at_in(&application(pid), at)
    })
}

/// Whether the system-wide hit `seen` is `pid`'s menu item `title`. The
/// system-wide hit test names whatever covers the point, so without one,
/// or with another app's element, nothing is known to show the item. For a
/// menu it can stop at the menu, and only then does `inside`, the app's
/// own hit test, say which item is there.
pub(super) fn names_item<R: MenuReads>(
    app: &R,
    pid: i32,
    title: &str,
    seen: Option<(i32, R::Node)>,
    inside: impl FnOnce() -> Option<R::Node>,
) -> bool {
    let Some((owner, hit)) = seen else {
        return false;
    };
    if owner != pid {
        return false;
    }
    let item = match enclosing(app, hit) {
        Enclosing::Item(item) => Some(item),
        Enclosing::Menu => inside().and_then(|hit| match enclosing(app, hit) {
            Enclosing::Item(item) => Some(item),
            Enclosing::Menu | Enclosing::Neither => None,
        }),
        Enclosing::Neither => None,
    };
    item.is_some_and(|item| app.text(&item, "AXTitle").ok().flatten().as_deref() == Some(title))
}

enum Enclosing<N> {
    Item(N),
    Menu,
    Neither,
}

/// The menu item or menu that `hit` is or is part of, as a label or
/// checkmark is: at most two `AXParent` hops up.
fn enclosing<R: MenuReads>(app: &R, hit: R::Node) -> Enclosing<R::Node> {
    let mut node = hit;
    for _ in 0..3 {
        let Ok(Some(role)) = app.role(&node) else {
            return Enclosing::Neither;
        };
        match menu_item_walk_step(Some(&role)) {
            MenuWalkStep::Press => return Enclosing::Item(node),
            MenuWalkStep::Stop if role == "AXMenu" => return Enclosing::Menu,
            MenuWalkStep::Stop => return Enclosing::Neither,
            MenuWalkStep::Up => match app.parent(&node) {
                Ok(Some(parent)) => node = parent,
                _ => return Enclosing::Neither,
            },
        }
    }
    Enclosing::Neither
}
