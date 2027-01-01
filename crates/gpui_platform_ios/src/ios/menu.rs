use super::CallbackSlot;
use gpui::{Action, KeyBinding, Keymap, Menu, MenuCommandState, MenuItem, SharedString};
use objc2::{MainThreadMarker, rc::Retained, runtime::ProtocolObject, sel};
use objc2_foundation::{NSArray, NSNumber, NSString};
use objc2_ui_kit::{
    UICommand, UIKeyCommand, UIKeyInputDelete, UIKeyInputDownArrow, UIKeyInputEnd,
    UIKeyInputEscape, UIKeyInputHome, UIKeyInputLeftArrow, UIKeyInputPageDown, UIKeyInputPageUp,
    UIKeyInputRightArrow, UIKeyInputUpArrow, UIKeyModifierFlags, UIMenu, UIMenuApplication,
    UIMenuBuilder, UIMenuEdit, UIMenuElement, UIMenuElementAttributes, UIMenuElementState,
    UIMenuFile, UIMenuFormat, UIMenuHelp, UIMenuIdentifier, UIMenuOptions, UIMenuSystem,
    UIMenuView, UIMenuWindow,
};
use std::cell::RefCell;

#[derive(Default)]
pub(super) struct IosMenuState {
    menus: RefCell<Vec<MenuNode>>,
    actions: RefCell<Vec<(Box<dyn Action>, bool)>>,
    pub(super) action: CallbackSlot<Box<dyn FnMut(&dyn Action)>>,
    pub(super) validate: CallbackSlot<Box<dyn FnMut(&dyn Action) -> Option<MenuCommandState>>>,
}

struct MenuNode {
    title: SharedString,
    entries: Vec<Entry>,
}

enum Entry {
    Separator,
    Command {
        title: SharedString,
        tag: usize,
        shortcut: Option<(String, UIKeyModifierFlags)>,
        checked: bool,
    },
    Submenu(MenuNode),
}

impl IosMenuState {
    pub(super) fn install(&self, menus: &[Menu], keymap: &Keymap) {
        let mut actions = Vec::new();
        let nodes = menus
            .iter()
            .map(|menu| menu_node(menu, keymap, &mut actions))
            .collect();
        *self.actions.borrow_mut() = actions;
        *self.menus.borrow_mut() = nodes;
        if let Some(mtm) = MainThreadMarker::new() {
            UIMenuSystem::mainSystem(mtm).setNeedsRebuild();
        }
    }

    pub(super) fn build(&self, builder: &ProtocolObject<dyn UIMenuBuilder>, mtm: MainThreadMarker) {
        let menus = self.menus.borrow();
        for (index, menu) in menus.iter().enumerate() {
            let elements = elements(&menu.entries, mtm);
            let standard = if index == 0 {
                Some(unsafe { UIMenuApplication })
            } else {
                standard_menu(&menu.title)
            };
            if let Some(identifier) = standard
                && builder.menuForIdentifier(identifier).is_some()
            {
                let group = inline_menu(&elements, mtm);
                if index == 0 {
                    builder.insertChildMenu_atEndOfMenuForIdentifier(&group, identifier);
                } else {
                    builder.insertChildMenu_atStartOfMenuForIdentifier(&group, identifier);
                }
                continue;
            }
            let submenu = UIMenu::menuWithTitle_children(
                &NSString::from_str(&menu.title),
                &NSArray::from_retained_slice(&elements),
                mtm,
            );
            builder.insertSiblingMenu_beforeMenuForIdentifier(&submenu, unsafe { UIMenuWindow });
        }
    }

    pub(super) fn perform(&self, command: &UICommand) {
        let Some(action) = self.action_for(command).map(|(action, _)| action) else {
            return;
        };
        self.action.with(|callback| callback(action.as_ref()));
    }

    pub(super) fn validate(&self, command: &UICommand) {
        let Some((action, disabled)) = self.action_for(command) else {
            return;
        };
        let enabled = self
            .validate
            .with(|validate| validate(action.as_ref()))
            .flatten()
            .is_some_and(|state| state.enabled);
        command.setAttributes(if enabled && !disabled {
            UIMenuElementAttributes::empty()
        } else {
            UIMenuElementAttributes::Disabled
        });
    }

    fn action_for(&self, command: &UICommand) -> Option<(Box<dyn Action>, bool)> {
        let tag = command.propertyList()?.downcast::<NSNumber>().ok()?;
        let actions = self.actions.borrow();
        let (action, disabled) = actions.get(tag.as_usize())?;
        Some((action.boxed_clone(), *disabled))
    }
}

fn menu_node(menu: &Menu, keymap: &Keymap, actions: &mut Vec<(Box<dyn Action>, bool)>) -> MenuNode {
    let entries = menu
        .items
        .iter()
        .filter_map(|item| match item {
            MenuItem::Separator => Some(Entry::Separator),
            MenuItem::Submenu(menu) => Some(Entry::Submenu(menu_node(menu, keymap, actions))),
            MenuItem::SystemMenu(_) => None,
            MenuItem::Action {
                name,
                action,
                checked,
                disabled,
                ..
            } => {
                let shortcut = keymap
                    .bindings_for_action_in_context(action.as_ref(), &[])
                    .next_back()
                    .and_then(shortcut);
                actions.push((action.boxed_clone(), *disabled));
                Some(Entry::Command {
                    title: name.clone(),
                    tag: actions.len() - 1,
                    shortcut,
                    checked: *checked,
                })
            }
        })
        .collect();
    MenuNode {
        title: menu.name.clone(),
        entries,
    }
}

fn shortcut(binding: &KeyBinding) -> Option<(String, UIKeyModifierFlags)> {
    let [stroke] = binding.keystrokes() else {
        return None;
    };
    let key = stroke.key();
    let input = match key {
        "enter" => "\r".to_string(),
        "tab" => "\t".to_string(),
        "space" => " ".to_string(),
        "backspace" => "\u{8}".to_string(),
        "escape" => unsafe { UIKeyInputEscape }.to_string(),
        "delete" => unsafe { UIKeyInputDelete }.to_string(),
        "up" => unsafe { UIKeyInputUpArrow }.to_string(),
        "down" => unsafe { UIKeyInputDownArrow }.to_string(),
        "left" => unsafe { UIKeyInputLeftArrow }.to_string(),
        "right" => unsafe { UIKeyInputRightArrow }.to_string(),
        "home" => unsafe { UIKeyInputHome }.to_string(),
        "end" => unsafe { UIKeyInputEnd }.to_string(),
        "pageup" => unsafe { UIKeyInputPageUp }.to_string(),
        "pagedown" => unsafe { UIKeyInputPageDown }.to_string(),
        key if key.chars().count() == 1 => key.to_string(),
        _ => return None,
    };
    let modifiers = stroke.modifiers();
    let mut flags = UIKeyModifierFlags::empty();
    flags.set(UIKeyModifierFlags::Command, modifiers.platform);
    flags.set(UIKeyModifierFlags::Control, modifiers.control);
    flags.set(UIKeyModifierFlags::Alternate, modifiers.alt);
    flags.set(UIKeyModifierFlags::Shift, modifiers.shift);
    Some((input, flags))
}

fn standard_menu(title: &str) -> Option<&'static UIMenuIdentifier> {
    unsafe {
        Some(match title {
            "File" => UIMenuFile,
            "Edit" => UIMenuEdit,
            "Format" => UIMenuFormat,
            "View" => UIMenuView,
            "Window" => UIMenuWindow,
            "Help" => UIMenuHelp,
            _ => return None,
        })
    }
}

fn inline_menu(elements: &[Retained<UIMenuElement>], mtm: MainThreadMarker) -> Retained<UIMenu> {
    UIMenu::menuWithTitle_image_identifier_options_children(
        &NSString::new(),
        None,
        None,
        UIMenuOptions::DisplayInline,
        &NSArray::from_retained_slice(elements),
        mtm,
    )
}

fn elements(entries: &[Entry], mtm: MainThreadMarker) -> Vec<Retained<UIMenuElement>> {
    let mut groups = vec![Vec::new()];
    for entry in entries {
        match entry {
            Entry::Separator => groups.push(Vec::new()),
            Entry::Submenu(menu) => {
                let submenu = UIMenu::menuWithTitle_children(
                    &NSString::from_str(&menu.title),
                    &NSArray::from_retained_slice(&elements(&menu.entries, mtm)),
                    mtm,
                );
                groups
                    .last_mut()
                    .unwrap()
                    .push(Retained::into_super(submenu));
            }
            Entry::Command {
                title,
                tag,
                shortcut,
                checked,
            } => {
                let title = NSString::from_str(title);
                let tag = NSNumber::new_usize(*tag);
                let command: Retained<UICommand> = match shortcut {
                    Some((input, flags)) => Retained::into_super(unsafe {
                        UIKeyCommand::commandWithTitle_image_action_input_modifierFlags_propertyList(
                            &title,
                            None,
                            sel!(gpuiMenuCommand:),
                            &NSString::from_str(input),
                            *flags,
                            Some(&tag),
                            mtm,
                        )
                    }),
                    None => unsafe {
                        UICommand::commandWithTitle_image_action_propertyList(
                            &title,
                            None,
                            sel!(gpuiMenuCommand:),
                            Some(&tag),
                            mtm,
                        )
                    },
                };
                if *checked {
                    command.setState(UIMenuElementState::On);
                }
                groups
                    .last_mut()
                    .unwrap()
                    .push(Retained::into_super(command));
            }
        }
    }
    groups.retain(|group| !group.is_empty());
    if groups.len() == 1 {
        return groups.pop().unwrap();
    }
    groups
        .iter()
        .map(|group| Retained::into_super(inline_menu(group, mtm)))
        .collect()
}
