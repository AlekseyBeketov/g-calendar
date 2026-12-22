use crate::domain::{DateOnly, GoogleTask, TaskList};

/// Task workspace scope shown in the filter control.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TaskWorkspaceFilter {
    All,
    Today,
    Upcoming,
    Overdue,
    WithoutDue,
}

/// Available task workspace presentations.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TaskWorkspacePresentation {
    #[default]
    List,
    Columns,
}

/// A board and its tasks, preserving both server board order and task order.
#[derive(Debug, PartialEq)]
pub struct TaskBoardGroup<'a> {
    pub board: &'a TaskList,
    pub tasks: Vec<&'a GoogleTask>,
}

/// Matches Swift's `localizedCaseInsensitiveContains` using Foundation on
/// macOS, with a Unicode lowercase fallback for non-Apple test targets.
pub(crate) fn localized_case_insensitive_contains(value: &str, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }

    #[cfg(target_vendor = "apple")]
    {
        use objc2_foundation::NSString;

        let value = NSString::from_str(value);
        let query = NSString::from_str(query);
        value.localizedCaseInsensitiveContainsString(&query)
    }

    #[cfg(not(target_vendor = "apple"))]
    {
        value.to_lowercase().contains(&query.to_lowercase())
    }
}

/// Keeps the selected list only when it still exists after a refresh.
pub fn valid_selected_list_id<'a>(
    selected_id: Option<&'a str>,
    lists: &[TaskList],
) -> Option<&'a str> {
    selected_id.filter(|selected| lists.iter().any(|list| list.id == *selected))
}

/// Deleted, completed, undated, and due-today tasks are not overdue.
pub fn is_overdue(task: &GoogleTask, today: DateOnly) -> bool {
    !task.deleted && !task.completed && task.due.is_some_and(|due| due < today)
}

/// Keep the selected Columns presentation at every viewport width. The
/// view owns horizontal scrolling and can also show a single selected list.
pub fn uses_column_board(presentation: TaskWorkspacePresentation) -> bool {
    presentation == TaskWorkspacePresentation::Columns
}

/// Clamps visible board widths to the same three-column layout used by SwiftUI.
pub fn board_column_width(available_width: f64, board_count: usize) -> f64 {
    let visible_count = board_count.clamp(1, 3) as f64;
    ((available_width - 48.0 - 16.0 * (visible_count - 1.0)) / visible_count).clamp(320.0, 420.0)
}

/// Filters tasks while retaining source order except for date-filtered views,
/// which sort ascending by due date and keep equal-date tasks stable.
pub fn filtered_tasks<'a>(
    tasks: &'a [GoogleTask],
    filter: TaskWorkspaceFilter,
    selected_task_list_id: Option<&str>,
    search_text: &str,
    today: DateOnly,
) -> Vec<&'a GoogleTask> {
    let mut matching: Vec<_> = tasks
        .iter()
        .filter(|task| {
            !task.deleted
                && selected_task_list_id.is_none_or(|list_id| task.task_list_id == list_id)
                && localized_case_insensitive_contains(&task.title, search_text)
                && match filter {
                    TaskWorkspaceFilter::All => true,
                    TaskWorkspaceFilter::Today => !task.completed && task.due == Some(today),
                    TaskWorkspaceFilter::Upcoming => {
                        !task.completed && task.due.is_some_and(|due| due > today)
                    }
                    TaskWorkspaceFilter::Overdue => {
                        !task.completed && task.due.is_some_and(|due| due < today)
                    }
                    TaskWorkspaceFilter::WithoutDue => !task.completed && task.due.is_none(),
                }
        })
        .collect();

    if matches!(
        filter,
        TaskWorkspaceFilter::Today | TaskWorkspaceFilter::Upcoming | TaskWorkspaceFilter::Overdue
    ) {
        matching.sort_by_key(|task| task.due);
    }
    matching
}

/// Builds the five fixed date/completion groups used in the task workspace.
/// Dated active tasks are ordered by due date; undated and completed tasks
/// retain their incoming order.
pub fn groups(tasks: &[GoogleTask], today: DateOnly) -> Vec<(&'static str, Vec<&GoogleTask>)> {
    let mut dated_active: Vec<_> = tasks
        .iter()
        .filter(|task| !task.completed && task.due.is_some())
        .collect();
    dated_active.sort_by_key(|task| task.due);
    let undated_active: Vec<_> = tasks
        .iter()
        .filter(|task| !task.completed && task.due.is_none())
        .collect();
    let active: Vec<_> = dated_active.into_iter().chain(undated_active).collect();

    vec![
        (
            "Просрочено",
            active
                .iter()
                .copied()
                .filter(|task| task.due.is_some_and(|due| due < today))
                .collect(),
        ),
        (
            "Сегодня",
            active
                .iter()
                .copied()
                .filter(|task| task.due == Some(today))
                .collect(),
        ),
        (
            "Предстоящие",
            active
                .iter()
                .copied()
                .filter(|task| task.due.is_some_and(|due| due > today))
                .collect(),
        ),
        (
            "Без срока",
            active
                .iter()
                .copied()
                .filter(|task| task.due.is_none())
                .collect(),
        ),
        (
            "Готово",
            tasks.iter().filter(|task| task.completed).collect(),
        ),
    ]
}

/// Groups tasks by their list ID. Empty boards remain visible, deleted tasks
/// are omitted, and active tasks precede completed tasks within each board.
pub fn board_groups<'a>(tasks: &'a [GoogleTask], lists: &'a [TaskList]) -> Vec<TaskBoardGroup<'a>> {
    lists
        .iter()
        .map(|board| {
            let mut active = Vec::new();
            let mut completed = Vec::new();
            for task in tasks
                .iter()
                .filter(|task| !task.deleted && task.task_list_id == board.id)
            {
                if task.completed {
                    completed.push(task);
                } else {
                    active.push(task);
                }
            }
            active.extend(completed);
            TaskBoardGroup {
                board,
                tasks: active,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{
        TaskWorkspaceFilter, TaskWorkspacePresentation, board_column_width, board_groups,
        filtered_tasks, groups, is_overdue, uses_column_board, valid_selected_list_id,
    };
    use crate::domain::{DateOnly, GoogleTask, TaskList};
    use std::collections::HashSet;

    fn date(value: &str) -> DateOnly {
        value.parse().unwrap()
    }

    fn task(
        id: &str,
        list: &str,
        title: &str,
        due: Option<&str>,
        completed: bool,
        deleted: bool,
    ) -> GoogleTask {
        GoogleTask {
            id: id.to_owned(),
            task_list_id: list.to_owned(),
            title: title.to_owned(),
            notes: None,
            due: due.map(date),
            completed,
            deleted,
            updated: None,
            position: None,
            parent: None,
        }
    }

    fn list(id: &str, title: &str) -> TaskList {
        TaskList {
            id: id.to_owned(),
            title: title.to_owned(),
            updated: None,
        }
    }

    #[test]
    fn filters_and_groups_preserve_date_and_completion_semantics() {
        let today = date("2026-10-02");
        let tasks = [
            task(
                "past",
                "a",
                "Synthetic past",
                Some("2026-10-01"),
                false,
                false,
            ),
            task(
                "today",
                "a",
                "Synthetic today",
                Some("2026-10-02"),
                false,
                false,
            ),
            task(
                "future",
                "a",
                "Synthetic future",
                Some("2026-10-03"),
                false,
                false,
            ),
            task("none", "a", "Synthetic timeless", None, false, false),
            task(
                "done",
                "a",
                "Synthetic completed",
                Some("2026-10-03"),
                true,
                false,
            ),
            task(
                "deleted",
                "a",
                "Synthetic deleted",
                Some("2026-10-03"),
                false,
                true,
            ),
            task(
                "other",
                "b",
                "Synthetic other list",
                Some("2026-10-03"),
                false,
                false,
            ),
            task("unicode", "a", "Ёлка", None, false, false),
        ];

        let ids = |filter| {
            filtered_tasks(&tasks, filter, Some("a"), "", today)
                .into_iter()
                .map(|task| task.id.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(TaskWorkspaceFilter::Today), ["today"]);
        assert_eq!(ids(TaskWorkspaceFilter::Upcoming), ["future"]);
        assert_eq!(ids(TaskWorkspaceFilter::Overdue), ["past"]);
        assert_eq!(ids(TaskWorkspaceFilter::WithoutDue), ["none", "unicode"]);
        assert_eq!(
            ids(TaskWorkspaceFilter::All),
            ["past", "today", "future", "none", "done", "unicode"]
        );

        let searched = filtered_tasks(&tasks, TaskWorkspaceFilter::All, Some("a"), "ёлКА", today);
        assert_eq!(searched.len(), 1);
        assert_eq!(searched[0].id, "unicode");

        let localized = task("localized", "a", "Ёлка café task 2 🎁", None, false, false);
        for query in ["ёлКА", "CAFÉ", "🎁"] {
            let results = filtered_tasks(
                std::slice::from_ref(&localized),
                TaskWorkspaceFilter::All,
                Some("a"),
                query,
                today,
            );
            assert_eq!(
                results.len(),
                1,
                "query {query:?} should match by Foundation rules"
            );
        }
        assert!(
            filtered_tasks(
                std::slice::from_ref(&localized),
                TaskWorkspaceFilter::All,
                Some("a"),
                "missing",
                today,
            )
            .is_empty()
        );

        let all = filtered_tasks(&tasks, TaskWorkspaceFilter::All, Some("a"), "", today);
        let all_owned: Vec<_> = all.into_iter().cloned().collect();
        let grouped = groups(&all_owned, today);
        assert_eq!(
            grouped.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
            [
                "Просрочено",
                "Сегодня",
                "Предстоящие",
                "Без срока",
                "Готово"
            ]
        );
        assert_eq!(
            grouped
                .iter()
                .map(|(_, tasks)| tasks
                    .iter()
                    .map(|task| task.id.as_str())
                    .collect::<Vec<_>>())
                .collect::<Vec<_>>(),
            [
                vec!["past"],
                vec!["today"],
                vec!["future"],
                vec!["none", "unicode"],
                vec!["done"]
            ]
        );

        assert!(is_overdue(&tasks[0], today));
        assert!(!is_overdue(&tasks[1], today));
        assert!(!is_overdue(&tasks[4], today));
        assert!(!is_overdue(&tasks[5], today));

        let lists = [list("a", "A")];
        assert_eq!(valid_selected_list_id(Some("a"), &lists), Some("a"));
        assert_eq!(valid_selected_list_id(Some("removed"), &lists), None);
        assert_eq!(valid_selected_list_id(None, &lists), None);
    }

    #[test]
    fn dated_filter_sort_is_stable_and_undated_order_is_unchanged() {
        let today = date("2026-10-02");
        let tasks = [
            task("later", "a", "later", Some("2026-10-07"), false, false),
            task("same-a", "a", "same a", Some("2026-10-03"), false, false),
            task("same-b", "a", "same b", Some("2026-10-03"), false, false),
            task("none-b", "a", "none b", None, false, false),
            task("none-a", "a", "none a", None, false, false),
        ];
        assert_eq!(
            filtered_tasks(&tasks, TaskWorkspaceFilter::Upcoming, Some("a"), "", today)
                .iter()
                .map(|task| task.id.as_str())
                .collect::<Vec<_>>(),
            ["same-a", "same-b", "later"]
        );
        let grouped = groups(&tasks, today);
        assert_eq!(
            grouped[2]
                .1
                .iter()
                .map(|task| task.id.as_str())
                .collect::<Vec<_>>(),
            ["same-a", "same-b", "later"]
        );
        assert_eq!(
            grouped[3]
                .1
                .iter()
                .map(|task| task.id.as_str())
                .collect::<Vec<_>>(),
            ["none-b", "none-a"]
        );
    }

    #[test]
    fn board_groups_keep_empty_boards_and_composite_task_identity() {
        let today = "2026-10-10";
        let boards = [list("a", "Same"), list("b", "Same"), list("empty", "Empty")];
        let tasks = [
            task("done", "a", "done", Some(today), true, false),
            task("shared", "a", "shared A", Some(today), false, false),
            task("shared", "b", "shared B", Some(today), false, false),
            task("deleted", "b", "deleted", Some(today), false, true),
        ];
        let groups = board_groups(&tasks, &boards);
        assert_eq!(
            groups
                .iter()
                .map(|group| group.board.id.as_str())
                .collect::<Vec<_>>(),
            ["a", "b", "empty"]
        );
        assert_eq!(
            groups
                .iter()
                .map(|group| group.tasks.len())
                .collect::<Vec<_>>(),
            [2, 1, 0]
        );
        assert_eq!(
            groups[0]
                .tasks
                .iter()
                .map(|task| task.id.as_str())
                .collect::<Vec<_>>(),
            ["shared", "done"]
        );
        let identities: HashSet<_> = groups
            .iter()
            .flat_map(|group| group.tasks.iter().map(|task| task.selection_identity()))
            .collect();
        assert_eq!(identities.len(), 3);

        assert!(!uses_column_board(TaskWorkspacePresentation::List));
        assert!(uses_column_board(TaskWorkspacePresentation::Columns));
        assert_eq!(board_column_width(1_100.0, 8), 340.0);
        assert_eq!(board_column_width(150.0, 1), 320.0);
    }
}
