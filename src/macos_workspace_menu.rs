//! Native workspace navigation attached to Winit's standard AppKit menu.
//!
//! Menu items deliver typed commands to the existing workspace dispatcher.
//! Keyboard equivalents remain in egui; registering them here would also
//! intercept editable field input or dispatch a chord twice.

use crate::shortcut_preferences::WorkspaceShortcutAction;
use eframe::egui;
use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{NSApplication, NSMenu, NSMenuItem};
use objc2_foundation::{MainThreadMarker, NSObject, ns_string};
use std::sync::mpsc::{self, Receiver, SyncSender};

const MAX_PENDING_ACTIONS: usize = 16;

fn action_from_tag(tag: isize) -> Option<WorkspaceShortcutAction> {
    let index = usize::try_from(tag).ok()?;
    WorkspaceShortcutAction::ALL.get(index).copied()
}

#[derive(Debug)]
struct MenuTargetState {
    sender: SyncSender<WorkspaceShortcutAction>,
    context: egui::Context,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements beyond using its
    // initializer and correct Objective-C signatures. AppKit calls this
    // target on the main thread.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = MenuTargetState]
    struct MenuTarget;

    impl MenuTarget {
        #[unsafe(method(gCalendarPerformWorkspaceCommand:))]
        fn perform_workspace_command(&self, sender: &NSMenuItem) {
            if sender.isEnabled()
                && let Some(action) = action_from_tag(sender.tag())
                && self.ivars().sender.try_send(action).is_ok()
            {
                self.ivars().context.request_repaint();
            }
        }
    }
);

impl MenuTarget {
    fn new(mtm: MainThreadMarker, state: MenuTargetState) -> Retained<Self> {
        let target = Self::alloc(mtm).set_ivars(state);
        // SAFETY: calls the superclass NSObject's no-argument initializer.
        unsafe { msg_send![super(target), init] }
    }
}

/// A submenu of the current application, kept alive by the running app.
pub struct NativeWorkspaceMenu {
    menu_bar: Retained<NSMenu>,
    root_item: Retained<NSMenuItem>,
    items: Vec<(WorkspaceShortcutAction, Retained<NSMenuItem>)>,
    receiver: Receiver<WorkspaceShortcutAction>,
    _target: Retained<MenuTarget>,
}

impl NativeWorkspaceMenu {
    /// Install after Winit initializes the default menu. If AppKit has no
    /// menu yet, keep keyboard navigation working and leave the menu alone.
    pub fn install(context: &egui::Context) -> Option<Self> {
        let main_thread = MainThreadMarker::new()?;
        let menu_bar = NSApplication::sharedApplication(main_thread).mainMenu()?;
        let title = ns_string!("Навигация");
        if menu_bar.itemWithTitle(title).is_some() {
            return None;
        }
        let (sender, receiver) = mpsc::sync_channel(MAX_PENDING_ACTIONS);
        let target = MenuTarget::new(
            main_thread,
            MenuTargetState {
                sender,
                context: context.clone(),
            },
        );
        let root_item = NSMenuItem::new(main_thread);
        root_item.setTitle(title);
        let menu = NSMenu::initWithTitle(NSMenu::alloc(main_thread), title);
        menu.setAutoenablesItems(false);
        let mut items = Vec::with_capacity(WorkspaceShortcutAction::ALL.len());
        for (index, action) in WorkspaceShortcutAction::ALL.into_iter().enumerate() {
            // SAFETY: the selector is implemented above, with the documented
            // single sender argument. The adapter retains the target until
            // the menu is removed and clears each item's unretained target.
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(main_thread),
                    &objc2_foundation::NSString::from_str(action.title()),
                    Some(sel!(gCalendarPerformWorkspaceCommand:)),
                    ns_string!(""),
                )
            };
            item.setTag(index as isize);
            item.setEnabled(false);
            // SAFETY: the receiver is a live NSObject subclass. Item targets
            // remain valid for the adapter's lifetime.
            unsafe { item.setTarget(Some(target.as_ref())) };
            menu.addItem(&item);
            items.push((action, item));
        }
        root_item.setSubmenu(Some(&menu));
        menu_bar.addItem(&root_item);
        Some(Self {
            menu_bar,
            root_item,
            items,
            receiver,
            _target: target,
        })
    }

    /// The window's current safety policy applies to menu clicks as well as
    /// keyboard navigation, including open dialogs and disabled operations.
    pub fn set_enabled(&self, action: WorkspaceShortcutAction, enabled: bool) {
        if let Some((_, item)) = self.items.iter().find(|(key, _)| *key == action)
            && item.isEnabled() != enabled
        {
            item.setEnabled(enabled);
        }
    }

    pub fn pending_actions(&self) -> impl Iterator<Item = WorkspaceShortcutAction> + '_ {
        self.receiver.try_iter()
    }
}

impl Drop for NativeWorkspaceMenu {
    fn drop(&mut self) {
        for (_, item) in &self.items {
            // SAFETY: nil is accepted and releases the unretained target
            // reference before the retained Rust field is dropped.
            unsafe { item.setTarget(None) };
        }
        if self.menu_bar.indexOfItem(&self.root_item) >= 0 {
            self.menu_bar.removeItem(&self.root_item);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_menu_tags_map_only_to_declared_workspace_actions() {
        for (index, action) in WorkspaceShortcutAction::ALL.into_iter().enumerate() {
            assert_eq!(action_from_tag(index as isize), Some(action));
        }
        for invalid in [-1, WorkspaceShortcutAction::ALL.len() as isize, isize::MAX] {
            assert_eq!(action_from_tag(invalid), None);
        }
    }
}
