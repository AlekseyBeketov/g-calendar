//! Typed, legacy-compatible workspace shortcut settings.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A shortcut configurable from the workspace settings.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum WorkspaceShortcutAction {
    Search,
    Today,
    NewItem,
    Refresh,
    Calendar,
    Tasks,
    PreviousPeriod,
    NextPeriod,
    ToggleSidebar,
}

impl WorkspaceShortcutAction {
    pub const ALL: [Self; 9] = [
        Self::Search,
        Self::Today,
        Self::NewItem,
        Self::Refresh,
        Self::Calendar,
        Self::Tasks,
        Self::PreviousPeriod,
        Self::NextPeriod,
        Self::ToggleSidebar,
    ];

    /// Stable key used by the existing `workspaceShortcuts.v1` JSON payload.
    pub const fn raw_id(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::Today => "today",
            Self::NewItem => "newItem",
            Self::Refresh => "refresh",
            Self::Calendar => "calendar",
            Self::Tasks => "tasks",
            Self::PreviousPeriod => "previousPeriod",
            Self::NextPeriod => "nextPeriod",
            Self::ToggleSidebar => "toggleSidebar",
        }
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::Search => "Поиск",
            Self::Today => "Сегодня",
            Self::NewItem => "Новое событие или задача",
            Self::Refresh => "Синхронизировать",
            Self::Calendar => "Календарь",
            Self::Tasks => "Задачи",
            Self::PreviousPeriod => "Предыдущий период",
            Self::NextPeriod => "Следующий период",
            Self::ToggleSidebar => "Свернуть / развернуть боковое меню",
        }
    }

    pub fn default_binding(self) -> WorkspaceShortcutBinding {
        let key = match self {
            Self::Search => "f",
            Self::Today => "t",
            Self::NewItem => "n",
            Self::Refresh => "r",
            Self::Calendar => "1",
            Self::Tasks => "2",
            Self::PreviousPeriod => "[",
            Self::NextPeriod => "]",
            Self::ToggleSidebar => "b",
        };
        WorkspaceShortcutBinding::new(key)
    }
}

/// One keyboard combination. The serialized field names intentionally match
/// Swift's synthesized `Codable` representation.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct WorkspaceShortcutBinding {
    pub key: String,
    pub command: bool,
    pub option: bool,
    pub control: bool,
    pub shift: bool,
}

impl WorkspaceShortcutBinding {
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            command: true,
            option: false,
            control: false,
            shift: false,
        }
    }

    pub fn normalized(&self) -> Self {
        let mut value = self.clone();
        value.key = self.key.to_lowercase();
        value
    }
}

/// The application stores this JSON in the legacy UserDefaults key.
#[derive(Clone, Debug, Default)]
pub struct WorkspaceShortcutSettings {
    bindings: BTreeMap<WorkspaceShortcutAction, WorkspaceShortcutBinding>,
}

impl WorkspaceShortcutSettings {
    pub const STORAGE_KEY: &'static str = "workspaceShortcuts.v1";

    pub fn binding(&self, action: WorkspaceShortcutAction) -> WorkspaceShortcutBinding {
        self.bindings
            .get(&action)
            .cloned()
            .unwrap_or_else(|| action.default_binding())
    }

    /// Returns the same localized validation copy as the existing settings UI.
    pub fn validation_message(
        &self,
        proposed: &WorkspaceShortcutBinding,
        action: WorkspaceShortcutAction,
    ) -> Option<String> {
        let value = proposed.normalized();
        let bytes = value.key.as_bytes();
        if bytes.len() != 1 || !(33..=126).contains(&bytes[0]) {
            return Some("Введите одну латинскую букву, цифру или знак.".to_owned());
        }
        if !value.command && !value.option && !value.control {
            return Some("Добавьте ⌘, ⌥ или ⌃, чтобы сочетание не мешало вводу текста.".to_owned());
        }
        // Native application and text-editing commands remain available.
        if value.command
            && !value.option
            && !value.control
            && ["q", "h", "m", "w", ",", "a", "c", "v", "x", "z"].contains(&value.key.as_str())
        {
            return Some("Это сочетание занято стандартной командой macOS.".to_owned());
        }
        if let Some(conflict) = WorkspaceShortcutAction::ALL
            .into_iter()
            .find(|other| *other != action && self.binding(*other) == value)
        {
            return Some(format!("Сочетание уже используется: {}.", conflict.title()));
        }
        None
    }

    /// Applies a valid binding; invalid proposals leave the model unchanged.
    pub fn update(
        &mut self,
        value: WorkspaceShortcutBinding,
        action: WorkspaceShortcutAction,
    ) -> Option<String> {
        if let Some(problem) = self.validation_message(&value, action) {
            return Some(problem);
        }
        self.bindings.insert(action, value.normalized());
        None
    }

    /// Decodes a legacy JSON payload. Missing or invalid data uses defaults.
    /// Unknown action IDs are ignored, as in the Swift model.
    pub fn load_json(data: Option<&[u8]>) -> Self {
        let Some(data) = data else {
            return Self::default();
        };
        let Ok(stored) = serde_json::from_slice::<BTreeMap<String, WorkspaceShortcutBinding>>(data)
        else {
            return Self::default();
        };

        let result = Self {
            bindings: WorkspaceShortcutAction::ALL
                .into_iter()
                .map(|action| {
                    let binding = stored
                        .get(action.raw_id())
                        .cloned()
                        .unwrap_or_else(|| action.default_binding())
                        .normalized();
                    (action, binding)
                })
                .collect(),
        };

        if WorkspaceShortcutAction::ALL.into_iter().any(|action| {
            result
                .validation_message(&result.binding(action), action)
                .is_some()
        }) {
            Self::default()
        } else {
            result
        }
    }

    /// Encodes all actions, including defaults, using the legacy JSON shape.
    pub fn save_json(&self) -> Result<Vec<u8>, serde_json::Error> {
        let values = WorkspaceShortcutAction::ALL
            .into_iter()
            .map(|action| (action.raw_id(), self.binding(action)))
            .collect::<BTreeMap<_, _>>();
        serde_json::to_vec(&values)
    }
}

impl PartialEq for WorkspaceShortcutSettings {
    fn eq(&self, other: &Self) -> bool {
        WorkspaceShortcutAction::ALL
            .into_iter()
            .all(|action| self.binding(action) == other.binding(action))
    }
}

impl Eq for WorkspaceShortcutSettings {}

#[cfg(test)]
mod tests {
    use super::{
        WorkspaceShortcutAction as Action, WorkspaceShortcutBinding as Binding,
        WorkspaceShortcutSettings as Settings,
    };
    use serde_json::{Value, json};

    #[test]
    fn defaults_match_the_existing_shortcut_contract() {
        let settings = Settings::default();
        let expected = [
            (Action::Search, "f"),
            (Action::Today, "t"),
            (Action::NewItem, "n"),
            (Action::Refresh, "r"),
            (Action::Calendar, "1"),
            (Action::Tasks, "2"),
            (Action::PreviousPeriod, "["),
            (Action::NextPeriod, "]"),
            (Action::ToggleSidebar, "b"),
        ];
        for (action, key) in expected {
            assert_eq!(settings.binding(action), Binding::new(key));
        }
        assert_eq!(Settings::STORAGE_KEY, "workspaceShortcuts.v1");
        assert_eq!(Action::NewItem.raw_id(), "newItem");
        assert_eq!(Action::ToggleSidebar.raw_id(), "toggleSidebar");
    }

    #[test]
    fn validation_preserves_character_modifier_reserved_and_collision_rules() {
        let settings = Settings::default();
        let invalid_key = "Введите одну латинскую букву, цифру или знак.";
        assert_eq!(
            settings.validation_message(&Binding::new(""), Action::Search),
            Some(invalid_key.to_owned())
        );
        assert_eq!(
            settings.validation_message(&Binding::new("é"), Action::Search),
            Some(invalid_key.to_owned())
        );
        assert_eq!(
            settings.validation_message(&Binding::new("ab"), Action::Search),
            Some(invalid_key.to_owned())
        );

        let mut no_modifiers = Binding::new("g");
        no_modifiers.command = false;
        assert_eq!(
            settings.validation_message(&no_modifiers, Action::Search),
            Some("Добавьте ⌘, ⌥ или ⌃, чтобы сочетание не мешало вводу текста.".to_owned())
        );

        for key in ["q", "h", "m", "w", ",", "a", "c", "v", "x", "z"] {
            assert_eq!(
                settings.validation_message(&Binding::new(key), Action::Search),
                Some("Это сочетание занято стандартной командой macOS.".to_owned()),
                "reserved key {key}"
            );
        }

        assert_eq!(
            settings.validation_message(&Binding::new("t"), Action::Search),
            Some("Сочетание уже используется: Сегодня.".to_owned())
        );

        let mut allowed_with_option = Binding::new("q");
        allowed_with_option.option = true;
        assert_eq!(
            settings.validation_message(&allowed_with_option, Action::Search),
            None
        );

        let mut shifted_reserved = Binding::new("Q");
        shifted_reserved.shift = true;
        assert_eq!(
            settings.validation_message(&shifted_reserved, Action::Search),
            Some("Это сочетание занято стандартной командой macOS.".to_owned())
        );
    }

    #[test]
    fn update_normalizes_keys_and_rejects_without_mutating_settings() {
        let mut settings = Settings::default();
        let mut proposed = Binding::new("G");
        proposed.option = true;
        assert_eq!(settings.update(proposed, Action::Search), None);
        let binding = settings.binding(Action::Search);
        assert_eq!(binding.key, "g");
        assert!(binding.command);
        assert!(binding.option);

        let before = settings.clone();
        assert!(settings.update(Binding::new("t"), Action::Search).is_some());
        assert_eq!(settings, before);
    }

    #[test]
    fn legacy_json_round_trips_all_actions_and_allows_complete_swaps() {
        let payload = json!({
            "search": {"key":"T","command":true,"option":false,"control":false,"shift":false},
            "today": {"key":"F","command":true,"option":false,"control":false,"shift":false}
        });
        let encoded = serde_json::to_vec(&payload).unwrap();
        let loaded = Settings::load_json(Some(&encoded));
        assert_eq!(loaded.binding(Action::Search).key, "t");
        assert_eq!(loaded.binding(Action::Today).key, "f");
        assert_eq!(
            loaded.binding(Action::Refresh),
            Action::Refresh.default_binding()
        );

        let saved = loaded.save_json().unwrap();
        let saved_value: Value = serde_json::from_slice(&saved).unwrap();
        assert_eq!(saved_value.as_object().unwrap().len(), Action::ALL.len());
        assert_eq!(saved_value["search"]["key"], "t");
        assert_eq!(saved_value["today"]["key"], "f");
        assert_eq!(Settings::load_json(Some(&saved)), loaded);
    }

    #[test]
    fn missing_malformed_or_invalid_payloads_fall_back_to_defaults() {
        let defaults = Settings::default();
        assert_eq!(Settings::load_json(None), defaults);
        assert_eq!(Settings::load_json(Some(b"not json")), defaults);
        assert_eq!(
            Settings::load_json(Some(br#"{"search":{"key":"f"}}"#)),
            defaults
        );

        let invalid = json!({
            "search": {"key":"t","command":true,"option":false,"control":false,"shift":false}
        });
        let invalid = serde_json::to_vec(&invalid).unwrap();
        assert_eq!(Settings::load_json(Some(&invalid)), defaults);
    }

    #[test]
    fn unknown_action_ids_are_ignored_but_payload_values_are_decoded() {
        let payload = json!({
            "futureAction": {"key":"g","command":true,"option":false,"control":false,"shift":false},
            "search": {"key":"G","command":true,"option":true,"control":false,"shift":false}
        });
        let encoded = serde_json::to_vec(&payload).unwrap();
        let loaded = Settings::load_json(Some(&encoded));
        assert_eq!(loaded.binding(Action::Search).key, "g");
        assert!(loaded.binding(Action::Search).option);
        assert_eq!(
            loaded.binding(Action::Today),
            Action::Today.default_binding()
        );
    }
}
