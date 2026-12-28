use crate::domain::TaskList;
use crate::task_ordering::TaskSortMode;
use crate::task_policy::TaskWorkspacePresentation;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{HashMap, HashSet};

/// Account-scoped task layout and ordering preferences. The optional layout
/// key extends the Swift-compatible ordering keys in the Rust profile file.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskWorkspacePreferences {
    sort_modes: HashMap<String, TaskSortMode>,
    board_order: Vec<String>,
    all_tasks_sort_mode: TaskSortMode,
    presentation: TaskWorkspacePresentation,
}

impl Default for TaskWorkspacePreferences {
    fn default() -> Self {
        Self::new(HashMap::new(), Vec::new())
    }
}

impl TaskWorkspacePreferences {
    pub fn new(sort_modes: HashMap<String, TaskSortMode>, board_order: Vec<String>) -> Self {
        let all_tasks_sort_mode = legacy_unified_sort_mode(&sort_modes);
        Self {
            sort_modes,
            board_order,
            all_tasks_sort_mode,
            presentation: TaskWorkspacePresentation::default(),
        }
    }

    pub fn presentation(&self) -> TaskWorkspacePresentation {
        self.presentation
    }

    pub fn set_presentation(&mut self, presentation: TaskWorkspacePresentation) {
        self.presentation = presentation;
    }

    /// Legacy per-list setting retained for Swift-compatible profile storage.
    /// The current workspace has one global sorting control, so rendering and
    /// task reordering both use `unified_sort_mode` instead.
    pub fn sort_mode(&self, board_id: &str) -> TaskSortMode {
        self.sort_modes
            .get(board_id)
            .copied()
            .unwrap_or(TaskSortMode::Manual)
    }

    pub fn set_sort_mode(&mut self, board_id: &str, mode: TaskSortMode) {
        self.sort_modes.insert(board_id.to_owned(), mode);
    }

    pub fn unified_sort_mode(&self) -> TaskSortMode {
        self.all_tasks_sort_mode
    }

    pub fn set_all_tasks_sort_mode(&mut self, mode: TaskSortMode) {
        self.all_tasks_sort_mode = mode;
    }

    pub fn board_order(&self) -> &[String] {
        &self.board_order
    }

    pub fn sort_modes(&self) -> &HashMap<String, TaskSortMode> {
        &self.sort_modes
    }

    /// Applies saved IDs first, skips stale/duplicate saved IDs, then appends
    /// new boards in their current server order.
    pub fn ordered_boards<'a>(&self, lists: &'a [TaskList]) -> Vec<&'a TaskList> {
        let by_id: HashMap<&str, &TaskList> =
            lists.iter().map(|list| (list.id.as_str(), list)).collect();
        let mut seen = HashSet::new();
        let mut ordered = Vec::new();

        for id in &self.board_order {
            if seen.insert(id.as_str())
                && let Some(list) = by_id.get(id.as_str())
            {
                ordered.push(*list);
            }
        }
        for list in lists {
            if seen.insert(list.id.as_str()) {
                ordered.push(list);
            }
        }
        ordered
    }

    /// Moves an existing board to the target's previous index.
    pub fn move_board(&mut self, board_id: &str, target_id: &str, lists: &[TaskList]) -> bool {
        if board_id == target_id {
            return false;
        }
        let mut ids: Vec<_> = self
            .ordered_boards(lists)
            .into_iter()
            .map(|list| list.id.clone())
            .collect();
        let Some(source) = ids.iter().position(|id| id == board_id) else {
            return false;
        };
        let Some(target) = ids.iter().position(|id| id == target_id) else {
            return false;
        };

        let moved = ids.remove(source);
        ids.insert(target, moved);
        self.board_order = ids;
        true
    }
}

impl<'de> Deserialize<'de> for TaskWorkspacePreferences {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct StoredPreferences {
            #[serde(default)]
            sort_modes: HashMap<String, TaskSortMode>,
            #[serde(default)]
            board_order: Vec<String>,
            all_tasks_sort_mode: Option<TaskSortMode>,
            #[serde(default)]
            presentation: TaskWorkspacePresentation,
        }

        let stored = StoredPreferences::deserialize(deserializer)?;
        let all_tasks_sort_mode = stored
            .all_tasks_sort_mode
            .unwrap_or_else(|| legacy_unified_sort_mode(&stored.sort_modes));
        Ok(Self {
            sort_modes: stored.sort_modes,
            board_order: stored.board_order,
            all_tasks_sort_mode,
            presentation: stored.presentation,
        })
    }
}

fn legacy_unified_sort_mode(sort_modes: &HashMap<String, TaskSortMode>) -> TaskSortMode {
    let mut modes = sort_modes.values().copied();
    let Some(first) = modes.next() else {
        return TaskSortMode::Date;
    };
    if modes.all(|mode| mode == first) {
        first
    } else {
        TaskSortMode::Date
    }
}

#[cfg(test)]
mod tests {
    use super::TaskWorkspacePreferences;
    use crate::domain::TaskList;
    use crate::task_ordering::TaskSortMode;
    use crate::task_policy::TaskWorkspacePresentation;
    use std::collections::HashMap;

    fn list(id: &str, title: &str) -> TaskList {
        TaskList {
            id: id.to_owned(),
            title: title.to_owned(),
            updated: None,
        }
    }

    #[test]
    fn legacy_defaults_and_explicit_unified_mode_match_swift_migration() {
        let empty = TaskWorkspacePreferences::default();
        assert_eq!(empty.unified_sort_mode(), TaskSortMode::Date);
        assert_eq!(empty.sort_mode("missing"), TaskSortMode::Manual);

        let legacy: TaskWorkspacePreferences =
            serde_json::from_str(r#"{"sortModes":{"a":"date"}}"#).unwrap();
        assert_eq!(legacy.unified_sort_mode(), TaskSortMode::Date);
        assert_eq!(legacy.sort_mode("a"), TaskSortMode::Date);

        let unanimous: TaskWorkspacePreferences =
            serde_json::from_str(r#"{"sortModes":{"a":"title","b":"title"},"boardOrder":[]}"#)
                .unwrap();
        assert_eq!(unanimous.unified_sort_mode(), TaskSortMode::Title);

        let mixed: TaskWorkspacePreferences =
            serde_json::from_str(r#"{"sortModes":{"a":"title","b":"manual"}}"#).unwrap();
        assert_eq!(mixed.unified_sort_mode(), TaskSortMode::Date);

        let explicit: TaskWorkspacePreferences =
            serde_json::from_str(r#"{"sortModes":{"a":"date"},"allTasksSortMode":"title"}"#)
                .unwrap();
        assert_eq!(explicit.unified_sort_mode(), TaskSortMode::Title);
        assert_eq!(explicit.sort_mode("a"), TaskSortMode::Date);
    }

    #[test]
    fn board_reconciliation_and_moves_preserve_identity_and_server_additions() {
        let lists = [list("a", "Same"), list("b", "Same"), list("empty", "Empty")];
        let mut preferences = TaskWorkspacePreferences::new(
            HashMap::from([("a".to_owned(), TaskSortMode::Date)]),
            vec!["b".into(), "gone".into(), "b".into(), "a".into()],
        );
        assert_eq!(
            preferences
                .ordered_boards(&lists)
                .iter()
                .map(|list| list.id.as_str())
                .collect::<Vec<_>>(),
            ["b", "a", "empty"]
        );
        assert_eq!(preferences.sort_mode("b"), TaskSortMode::Manual);

        assert!(preferences.move_board("a", "empty", &lists));
        assert_eq!(preferences.board_order(), ["b", "empty", "a"]);
        assert!(preferences.move_board("a", "b", &lists));
        assert_eq!(preferences.board_order(), ["a", "b", "empty"]);

        let before = preferences.clone();
        assert!(!preferences.move_board("unknown", "a", &lists));
        assert!(!preferences.move_board("a", "missing", &lists));
        assert!(!preferences.move_board("a", "a", &lists));
        assert_eq!(preferences, before);

        preferences.set_sort_mode("b", TaskSortMode::Title);
        assert_eq!(preferences.sort_mode("b"), TaskSortMode::Title);
        assert_eq!(preferences.unified_sort_mode(), TaskSortMode::Date);
        preferences.set_all_tasks_sort_mode(TaskSortMode::Title);
        assert_eq!(preferences.unified_sort_mode(), TaskSortMode::Title);
        assert_eq!(preferences.sort_mode("a"), TaskSortMode::Date);
    }

    #[test]
    fn old_preferences_default_to_list_without_losing_order_or_sort() {
        let saved: TaskWorkspacePreferences =
            serde_json::from_str(r#"{"sortModes":{"board":"title"},"boardOrder":["board"]}"#)
                .unwrap();
        assert_eq!(saved.presentation(), TaskWorkspacePresentation::List);
        assert_eq!(saved.board_order(), ["board"]);
        assert_eq!(saved.sort_mode("board"), TaskSortMode::Title);
    }

    #[test]
    fn serialization_uses_exact_camel_case_fields_and_round_trips() {
        let mut preferences = TaskWorkspacePreferences::default();
        preferences.set_sort_mode("board", TaskSortMode::Title);
        preferences.set_all_tasks_sort_mode(TaskSortMode::Date);
        preferences.set_presentation(TaskWorkspacePresentation::Columns);
        let value = serde_json::to_value(&preferences).unwrap();
        let object = value.as_object().unwrap();
        assert_eq!(object.len(), 4);
        assert_eq!(value["presentation"], "columns");
        assert!(object.contains_key("sortModes"));
        assert!(object.contains_key("boardOrder"));
        assert!(object.contains_key("allTasksSortMode"));
        assert_eq!(value["sortModes"]["board"], "title");
        assert_eq!(value["allTasksSortMode"], "date");
        assert_eq!(
            serde_json::from_value::<TaskWorkspacePreferences>(value).unwrap(),
            preferences
        );
    }
}
