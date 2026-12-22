use crate::domain::{GoogleTask, TaskSelectionIdentity};
use std::collections::HashSet;

/// Keyboard actions supported by the task workspace.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TaskKeyboardCommand {
    Previous,
    Next,
    Edit,
    ToggleCompletion,
}

/// Maps macOS key codes to task actions while leaving modified and native
/// focus-navigation keys in the responder chain.
pub fn command(key_code: u16, has_modifiers: bool, is_repeat: bool) -> Option<TaskKeyboardCommand> {
    if has_modifiers {
        return None;
    }

    match key_code {
        126 => Some(TaskKeyboardCommand::Previous),
        125 => Some(TaskKeyboardCommand::Next),
        36 | 76 if !is_repeat => Some(TaskKeyboardCommand::Edit),
        49 if !is_repeat => Some(TaskKeyboardCommand::ToggleCompletion),
        _ => None,
    }
}

/// Returns tasks that participate in keyboard navigation, respecting
/// collapsed list groups while keeping all column tasks visible.
pub fn visible_tasks<'a>(
    filtered_tasks: &'a [GoogleTask],
    groups: &[(&str, Vec<&'a GoogleTask>)],
    uses_groups: bool,
    uses_columns: bool,
    collapsed_groups: &HashSet<String>,
) -> Vec<&'a GoogleTask> {
    if !uses_groups {
        return filtered_tasks.iter().collect();
    }

    groups
        .iter()
        .filter(|(group_id, _)| uses_columns || !collapsed_groups.contains(*group_id))
        .flat_map(|(_, tasks)| tasks.iter().copied())
        .collect()
}

/// Moves selection by one visible row. Selection stops at either boundary;
/// when no visible selection exists, Up enters at the end and other commands
/// enter at the beginning, matching the workspace's previous behavior.
pub fn moved_selection(
    selected: Option<&TaskSelectionIdentity>,
    visible: &[TaskSelectionIdentity],
    command: TaskKeyboardCommand,
) -> Option<TaskSelectionIdentity> {
    if visible.is_empty() {
        return None;
    }

    let Some(index) = selected.and_then(|selected| visible.iter().position(|id| id == selected))
    else {
        return if command == TaskKeyboardCommand::Previous {
            visible.last().cloned()
        } else {
            visible.first().cloned()
        };
    };

    match command {
        TaskKeyboardCommand::Previous => Some(visible[index.saturating_sub(1)].clone()),
        TaskKeyboardCommand::Next => Some(visible[(index + 1).min(visible.len() - 1)].clone()),
        TaskKeyboardCommand::Edit | TaskKeyboardCommand::ToggleCompletion => {
            Some(visible[index].clone())
        }
    }
}

/// Keeps a still-visible selection or moves a removed selection to its prior
/// visible index, clamped to the new list. A refresh never creates selection.
pub fn reconciled_selection(
    selected: Option<&TaskSelectionIdentity>,
    previous: &[TaskSelectionIdentity],
    visible: &[TaskSelectionIdentity],
) -> Option<TaskSelectionIdentity> {
    let selected = selected?;
    if visible.contains(selected) {
        return Some(selected.clone());
    }
    if visible.is_empty() {
        return None;
    }

    let previous_index = previous
        .iter()
        .position(|identity| identity == selected)
        .unwrap_or_default();
    visible.get(previous_index.min(visible.len() - 1)).cloned()
}

/// Builds the stable selection key for a task. Google task IDs are scoped to
/// their list, so same-ID tasks on different lists remain distinct.
pub fn identity(task: &GoogleTask) -> TaskSelectionIdentity {
    task.selection_identity()
}

#[cfg(test)]
mod tests {
    use super::{
        TaskKeyboardCommand, command, identity, moved_selection, reconciled_selection,
        visible_tasks,
    };
    use crate::domain::{GoogleTask, TaskSelectionIdentity};
    use std::collections::HashSet;

    fn task(id: &str, list: &str, title: &str, completed: bool) -> GoogleTask {
        GoogleTask {
            id: id.to_owned(),
            task_list_id: list.to_owned(),
            title: title.to_owned(),
            notes: None,
            due: None,
            completed,
            deleted: false,
            updated: None,
            position: None,
            parent: None,
        }
    }

    fn task_id(list: &str, id: &str) -> TaskSelectionIdentity {
        TaskSelectionIdentity {
            task_list_id: list.to_owned(),
            task_id: id.to_owned(),
        }
    }

    #[test]
    fn key_commands_preserve_native_responder_behavior() {
        assert_eq!(
            command(126, false, true),
            Some(TaskKeyboardCommand::Previous)
        );
        assert_eq!(command(125, false, false), Some(TaskKeyboardCommand::Next));
        assert_eq!(command(36, false, false), Some(TaskKeyboardCommand::Edit));
        assert_eq!(command(76, false, false), Some(TaskKeyboardCommand::Edit));
        assert_eq!(
            command(49, false, false),
            Some(TaskKeyboardCommand::ToggleCompletion)
        );

        for key in [36, 76, 49] {
            assert_eq!(
                command(key, false, true),
                None,
                "action key {key} must not repeat"
            );
        }
        for key in [126, 125, 36, 49] {
            assert_eq!(
                command(key, true, false),
                None,
                "modified key {key} stays native"
            );
        }
        assert_eq!(
            command(48, false, false),
            None,
            "Tab remains focus navigation"
        );
        assert_eq!(command(0, false, false), None);
    }

    #[test]
    fn task_identity_and_movement_are_list_scoped_and_clamped() {
        let a = task("shared-id", "list-a", "A", false);
        let b = task("shared-id", "list-b", "B", false);
        let c = task("completed", "list-a", "C", true);
        let ids = [identity(&a), identity(&b), identity(&c)];
        assert_ne!(ids[0], ids[1]);

        assert_eq!(
            moved_selection(None, &ids, TaskKeyboardCommand::Next),
            Some(ids[0].clone())
        );
        assert_eq!(
            moved_selection(None, &ids, TaskKeyboardCommand::Previous),
            Some(ids[2].clone())
        );
        assert_eq!(
            moved_selection(Some(&ids[0]), &ids, TaskKeyboardCommand::Previous),
            Some(ids[0].clone())
        );
        assert_eq!(
            moved_selection(Some(&ids[2]), &ids, TaskKeyboardCommand::Next),
            Some(ids[2].clone())
        );
        assert_eq!(
            moved_selection(Some(&ids[0]), &ids, TaskKeyboardCommand::Next),
            Some(ids[1].clone())
        );
        assert_eq!(
            moved_selection(Some(&ids[1]), &ids, TaskKeyboardCommand::Edit),
            Some(ids[1].clone())
        );
        assert_eq!(moved_selection(None, &[], TaskKeyboardCommand::Next), None);

        assert_eq!(
            reconciled_selection(Some(&ids[1]), &ids, &[ids[0].clone(), ids[2].clone()]),
            Some(ids[2].clone())
        );
        assert_eq!(
            reconciled_selection(Some(&ids[2]), &ids, &[ids[0].clone()]),
            Some(ids[0].clone())
        );
        assert_eq!(reconciled_selection(None, &ids, &ids), None);
        assert_eq!(reconciled_selection(Some(&ids[0]), &ids, &[]), None);

        let unknown = task_id("missing-list", "shared-id");
        assert_eq!(
            reconciled_selection(Some(&unknown), &ids, &[ids[0].clone()]),
            Some(ids[0].clone())
        );
    }

    #[test]
    fn visible_task_order_uses_groups_and_column_collapse_rules() {
        let a = task("shared", "a", "A", false);
        let b = task("shared", "b", "B", false);
        let c = task("completed", "a", "C", true);
        let filtered = [a.clone(), b.clone(), c.clone()];
        let groups = [("undated", vec![&a, &b]), ("completed", vec![&c])];
        let collapsed = HashSet::from(["completed".to_owned()]);

        assert_eq!(
            visible_tasks(&filtered, &groups, true, false, &collapsed)
                .into_iter()
                .map(identity)
                .collect::<Vec<_>>(),
            [identity(&a), identity(&b)]
        );
        assert_eq!(
            visible_tasks(&filtered, &groups, true, true, &collapsed)
                .into_iter()
                .map(identity)
                .collect::<Vec<_>>(),
            [identity(&a), identity(&b), identity(&c)]
        );
        assert_eq!(
            visible_tasks(&filtered, &groups, false, true, &collapsed)
                .into_iter()
                .map(identity)
                .collect::<Vec<_>>(),
            [identity(&a), identity(&b), identity(&c)]
        );
    }
}
