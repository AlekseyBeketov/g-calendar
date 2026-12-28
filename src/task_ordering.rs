use crate::domain::{DateOnly, GoogleTask, TaskSelectionIdentity};
#[cfg(target_vendor = "apple")]
use objc2_foundation::{NSComparisonResult, NSString};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Ordering modes exposed by the task workspace.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskSortMode {
    Manual,
    Date,
    Title,
}

impl TaskSortMode {
    pub fn title(self) -> &'static str {
        match self {
            Self::Manual => "Свой порядок",
            Self::Date => "Дата",
            Self::Title => "Название",
        }
    }

    pub fn allows_reorder(self) -> bool {
        self != Self::Title
    }

    /// Date order allows manual ordering of siblings with exactly the same
    /// deadline, including undated tasks. A drag must not change the date.
    pub fn allows_due_pair(self, source: Option<DateOnly>, target: Option<DateOnly>) -> bool {
        match self {
            Self::Manual => true,
            Self::Date => source == target,
            Self::Title => false,
        }
    }
}

/// A sparse chronological group used by the task list presentation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskDateGroup {
    pub id: String,
    pub title: String,
    pub tasks: Vec<GoogleTask>,
    pub is_overdue: bool,
    pub is_today: bool,
}

/// Stable task ordering and sibling navigation rules.
pub struct TaskOrdering;

impl TaskOrdering {
    /// Sorts active tasks first and completed tasks last.
    pub fn sorted(tasks: &[GoogleTask], mode: TaskSortMode) -> Vec<GoogleTask> {
        let active: Vec<_> = (0..tasks.len())
            .filter(|&index| !tasks[index].completed)
            .collect();
        let completed: Vec<_> = (0..tasks.len())
            .filter(|&index| tasks[index].completed)
            .collect();

        let mut ordered = ordered_indices(tasks, &active, mode);
        ordered.extend(ordered_indices(tasks, &completed, mode));
        ordered
            .into_iter()
            .map(|index| tasks[index].clone())
            .collect()
    }

    /// Returns active siblings from the same task list and parent, in server/manual order.
    pub fn siblings(task: &GoogleTask, tasks: &[GoogleTask]) -> Vec<GoogleTask> {
        let indices: Vec<_> = tasks
            .iter()
            .enumerate()
            .filter_map(|(index, candidate)| {
                (candidate.task_list_id == task.task_list_id
                    && candidate.parent == task.parent
                    && !candidate.completed
                    && !candidate.deleted)
                    .then_some(index)
            })
            .collect();
        sibling_order_indices(tasks, &indices)
            .into_iter()
            .map(|index| tasks[index].clone())
            .collect()
    }

    /// Finds the predecessor that should be sent when moving `task` before `target`.
    pub fn previous_for_move(
        task: &GoogleTask,
        target: &GoogleTask,
        tasks: &[GoogleTask],
    ) -> Option<GoogleTask> {
        if task.id == target.id
            || task.task_list_id != target.task_list_id
            || task.parent != target.parent
            || task.completed
            || target.completed
            || task.deleted
            || target.deleted
        {
            return None;
        }

        let candidates: Vec<_> = Self::siblings(task, tasks)
            .into_iter()
            .filter(|candidate| candidate.id != task.id)
            .collect();
        let target_index = candidates
            .iter()
            .position(|candidate| candidate.id == target.id)?;
        (target_index > 0).then(|| candidates[target_index - 1].clone())
    }

    /// Creates date groups from source tasks, omitting deleted tasks first.
    pub fn date_groups(tasks: &[GoogleTask], today: DateOnly) -> Vec<TaskDateGroup> {
        let visible: Vec<_> = tasks.iter().filter(|task| !task.deleted).cloned().collect();
        let ordered = Self::sorted(&visible, TaskSortMode::Date);
        Self::date_groups_from_sorted_tasks(&ordered, today)
    }

    /// Groups an already ordered view without changing equal-date task order.
    pub fn date_groups_from_sorted_tasks(
        ordered: &[GoogleTask],
        today: DateOnly,
    ) -> Vec<TaskDateGroup> {
        let active: Vec<_> = ordered.iter().filter(|task| !task.completed).collect();
        let mut groups = Vec::new();

        let overdue: Vec<_> = active
            .iter()
            .filter(|task| task.due.is_some_and(|due| due < today))
            .map(|task| (*task).clone())
            .collect();
        if !overdue.is_empty() {
            groups.push(TaskDateGroup {
                id: "overdue".to_owned(),
                title: "Просроченные".to_owned(),
                tasks: overdue,
                is_overdue: true,
                is_today: false,
            });
        }

        let mut by_date: BTreeMap<DateOnly, Vec<GoogleTask>> = BTreeMap::new();
        for task in active
            .iter()
            .filter(|task| task.due.is_some_and(|due| due >= today))
        {
            let due = task.due.expect("date filter guarantees a due date");
            by_date.entry(due).or_default().push((*task).clone());
        }
        let tomorrow = today.checked_add_days(1);
        for (day, tasks) in by_date {
            let is_today = day == today;
            let title = if is_today {
                "Сегодня".to_owned()
            } else if Some(day) == tomorrow {
                "Завтра".to_owned()
            } else {
                russian_date_title(day)
            };
            groups.push(TaskDateGroup {
                id: format!("date:{day}"),
                title,
                tasks,
                is_overdue: false,
                is_today,
            });
        }

        let undated: Vec<_> = active
            .iter()
            .filter(|task| task.due.is_none())
            .map(|task| (*task).clone())
            .collect();
        if !undated.is_empty() {
            groups.push(TaskDateGroup {
                id: "undated".to_owned(),
                title: "Без срока".to_owned(),
                tasks: undated,
                is_overdue: false,
                is_today: false,
            });
        }

        let completed: Vec<_> = ordered
            .iter()
            .filter(|task| task.completed)
            .cloned()
            .collect();
        if !completed.is_empty() {
            groups.push(TaskDateGroup {
                id: "completed".to_owned(),
                title: "Готово".to_owned(),
                tasks: completed,
                is_overdue: false,
                is_today: false,
            });
        }
        groups
    }
}

/// Reports whether an incomplete sibling can move by `direction` in manual order.
#[derive(Clone, Debug, Default)]
pub struct ShiftAvailability {
    positions: HashMap<TaskSelectionIdentity, (usize, usize)>,
}

impl ShiftAvailability {
    pub fn new(tasks: &[GoogleTask]) -> Self {
        let mut groups: HashMap<(String, Option<String>), Vec<usize>> = HashMap::new();
        for (index, task) in tasks.iter().enumerate() {
            if !task.completed && !task.deleted {
                groups
                    .entry((task.task_list_id.clone(), task.parent.clone()))
                    .or_default()
                    .push(index);
            }
        }

        let mut positions = HashMap::new();
        for indices in groups.values() {
            let ordered = sibling_order_indices(tasks, indices);
            for (index, task_index) in ordered.iter().copied().enumerate() {
                positions.insert(
                    tasks[task_index].selection_identity(),
                    (index, ordered.len()),
                );
            }
        }
        Self { positions }
    }

    pub fn can_shift(&self, task: &GoogleTask, direction: i32) -> bool {
        if task.completed || task.deleted {
            return false;
        }
        let Some((index, count)) = self.positions.get(&task.selection_identity()) else {
            return false;
        };
        let Some(target) = (*index as i64).checked_add(i64::from(direction)) else {
            return false;
        };
        (0..*count as i64).contains(&target)
    }
}

fn ordered_indices(tasks: &[GoogleTask], indices: &[usize], mode: TaskSortMode) -> Vec<usize> {
    if mode == TaskSortMode::Manual {
        return tree_order(tasks, indices);
    }

    if mode == TaskSortMode::Title {
        return title_ordered_indices(tasks, indices);
    }

    let mut ordered = indices.to_vec();
    ordered.sort_by(|left, right| {
        let left_task = &tasks[*left];
        let right_task = &tasks[*right];
        compare_due(left_task.due, right_task.due)
            .then_with(|| left_task.task_list_id.cmp(&right_task.task_list_id))
            .then_with(|| left_task.parent.cmp(&right_task.parent))
            .then_with(|| left_task.position.cmp(&right_task.position))
            .then_with(|| left_task.id.cmp(&right_task.id))
            .then_with(|| left.cmp(right))
    });
    ordered
}

fn title_ordered_indices(tasks: &[GoogleTask], indices: &[usize]) -> Vec<usize> {
    #[cfg(target_vendor = "apple")]
    {
        // Build each Foundation string once per sort instead of once per
        // comparator call; localized comparison runs O(n log n) times.
        let mut prepared: Vec<_> = indices
            .iter()
            .copied()
            .map(|index| (index, NSString::from_str(&tasks[index].title)))
            .collect();
        prepared.sort_by(|(left, left_title), (right, right_title)| {
            let left_task = &tasks[*left];
            let right_task = &tasks[*right];
            foundation_ordering(left_title.localizedStandardCompare(right_title))
                .then_with(|| left_task.id.cmp(&right_task.id))
                .then_with(|| left_task.task_list_id.cmp(&right_task.task_list_id))
                .then_with(|| left.cmp(right))
        });
        prepared.into_iter().map(|(index, _)| index).collect()
    }

    #[cfg(not(target_vendor = "apple"))]
    {
        let mut ordered = indices.to_vec();
        ordered.sort_by(|left, right| {
            let left_task = &tasks[*left];
            let right_task = &tasks[*right];
            natural_case_insensitive_cmp(&left_task.title, &right_task.title)
                .then_with(|| left_task.id.cmp(&right_task.id))
                .then_with(|| left_task.task_list_id.cmp(&right_task.task_list_id))
                .then_with(|| left.cmp(right))
        });
        ordered
    }
}

#[cfg(target_vendor = "apple")]
fn foundation_ordering(result: NSComparisonResult) -> Ordering {
    match result {
        NSComparisonResult::Ascending => Ordering::Less,
        NSComparisonResult::Same => Ordering::Equal,
        NSComparisonResult::Descending => Ordering::Greater,
    }
}

fn compare_due(left: Option<DateOnly>, right: Option<DateOnly>) -> Ordering {
    match (left, right) {
        (Some(left), Some(right)) => left.cmp(&right),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

#[cfg(not(target_vendor = "apple"))]
fn natural_case_insensitive_cmp(left: &str, right: &str) -> Ordering {
    let left = left.to_lowercase();
    let right = right.to_lowercase();
    let left: Vec<_> = left.chars().collect();
    let right: Vec<_> = right.chars().collect();
    let (mut left_index, mut right_index) = (0, 0);

    while left_index < left.len() && right_index < right.len() {
        let left_char = left[left_index];
        let right_char = right[right_index];
        if left_char.is_ascii_digit() && right_char.is_ascii_digit() {
            let left_end = digit_run_end(&left, left_index);
            let right_end = digit_run_end(&right, right_index);
            let left_significant = significant_digit_start(&left, left_index, left_end);
            let right_significant = significant_digit_start(&right, right_index, right_end);
            let left_significant_len = left_end - left_significant;
            let right_significant_len = right_end - right_significant;
            let number_order = left_significant_len
                .cmp(&right_significant_len)
                .then_with(|| {
                    left[left_significant..left_end].cmp(&right[right_significant..right_end])
                });
            if number_order != Ordering::Equal {
                return number_order;
            }
            left_index = left_end;
            right_index = right_end;
        } else {
            let order = left_char.cmp(&right_char);
            if order != Ordering::Equal {
                return order;
            }
            left_index += 1;
            right_index += 1;
        }
    }

    (left.len() - left_index).cmp(&(right.len() - right_index))
}

#[cfg(not(target_vendor = "apple"))]
fn digit_run_end(value: &[char], start: usize) -> usize {
    let mut end = start;
    while end < value.len() && value[end].is_ascii_digit() {
        end += 1;
    }
    end
}

#[cfg(not(target_vendor = "apple"))]
fn significant_digit_start(value: &[char], start: usize, end: usize) -> usize {
    let first_nonzero = (start..end).find(|index| value[*index] != '0');
    first_nonzero.unwrap_or(end.saturating_sub(1))
}

fn tree_order(tasks: &[GoogleTask], indices: &[usize]) -> Vec<usize> {
    let mut board_order = Vec::new();
    let mut seen_boards = HashSet::new();
    let mut boards: HashMap<&str, Vec<usize>> = HashMap::new();
    for index in indices.iter().copied() {
        let board_id = tasks[index].task_list_id.as_str();
        if seen_boards.insert(board_id.to_owned()) {
            board_order.push(board_id);
        }
        boards.entry(board_id).or_default().push(index);
    }

    let mut output = Vec::with_capacity(indices.len());
    for board_id in board_order {
        let board = &boards[board_id];
        let ids: HashSet<&str> = board
            .iter()
            .map(|index| tasks[*index].id.as_str())
            .collect();
        let mut children: HashMap<Option<String>, Vec<usize>> = HashMap::new();
        for index in board.iter().copied() {
            children
                .entry(tasks[index].parent.clone())
                .or_default()
                .push(index);
        }
        for siblings in children.values_mut() {
            *siblings = sibling_order_indices(tasks, siblings);
        }

        let mut visited = HashSet::new();
        let roots: Vec<_> = board
            .iter()
            .copied()
            .filter(|index| {
                tasks[*index]
                    .parent
                    .as_deref()
                    .is_none_or(|parent| !ids.contains(parent))
            })
            .collect();
        walk_tree(
            tasks,
            sibling_order_indices(tasks, &roots),
            &children,
            &mut visited,
            &mut output,
        );

        // Malformed/cyclic trees remain visible and terminate deterministically.
        walk_tree(
            tasks,
            sibling_order_indices(tasks, board),
            &children,
            &mut visited,
            &mut output,
        );
    }
    output
}

fn walk_tree(
    tasks: &[GoogleTask],
    seeds: Vec<usize>,
    children: &HashMap<Option<String>, Vec<usize>>,
    visited: &mut HashSet<String>,
    output: &mut Vec<usize>,
) {
    let mut stack: Vec<_> = seeds.into_iter().rev().collect();
    while let Some(index) = stack.pop() {
        if !visited.insert(tasks[index].id.clone()) {
            continue;
        }
        output.push(index);
        if let Some(children) = children.get(&Some(tasks[index].id.clone())) {
            stack.extend(children.iter().rev().copied());
        }
    }
}

/// Applies the legacy sibling-position rule: if any position is missing/empty,
/// preserve the input order for the whole sibling group.
fn sibling_order_indices(tasks: &[GoogleTask], indices: &[usize]) -> Vec<usize> {
    if indices
        .iter()
        .any(|index| tasks[*index].position.as_deref().is_none_or(str::is_empty))
    {
        return indices.to_vec();
    }

    let mut ordered = indices.to_vec();
    ordered.sort_by(|left, right| {
        tasks[*left]
            .position
            .cmp(&tasks[*right].position)
            .then_with(|| left.cmp(right))
    });
    ordered
}

fn russian_date_title(date: DateOnly) -> String {
    const MONTHS: [&str; 12] = [
        "января",
        "февраля",
        "марта",
        "апреля",
        "мая",
        "июня",
        "июля",
        "августа",
        "сентября",
        "октября",
        "ноября",
        "декабря",
    ];
    format!(
        "{} {} {}",
        date.day(),
        MONTHS[date.month() as usize - 1],
        date.year()
    )
}

#[cfg(test)]
mod tests {
    use super::{ShiftAvailability, TaskDateGroup, TaskOrdering, TaskSortMode};
    use crate::domain::{DateOnly, GoogleTask};
    use std::cmp::Ordering;
    use std::collections::HashSet;

    fn date(value: &str) -> DateOnly {
        value.parse().unwrap()
    }

    #[allow(clippy::too_many_arguments)] // Fixture builder mirrors the complete Google task state.
    fn task(
        id: &str,
        list: &str,
        position: Option<&str>,
        parent: Option<&str>,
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
            position: position.map(str::to_owned),
            parent: parent.map(str::to_owned),
        }
    }

    fn group_ids(groups: &[TaskDateGroup]) -> Vec<Vec<(&str, &str)>> {
        groups
            .iter()
            .map(|group| {
                group
                    .tasks
                    .iter()
                    .map(|task| (task.task_list_id.as_str(), task.id.as_str()))
                    .collect()
            })
            .collect()
    }

    #[test]
    fn manual_tree_order_uses_sibling_positions_and_keeps_malformed_tasks() {
        let tasks = [
            task(
                "child",
                "a",
                Some("100"),
                Some("parent"),
                "child",
                None,
                false,
                false,
            ),
            task(
                "parent",
                "a",
                Some("200"),
                None,
                "parent",
                None,
                false,
                false,
            ),
            task("first", "a", Some("100"), None, "first", None, false, false),
            task("done", "a", Some("000"), None, "done", None, true, false),
            task(
                "foreign",
                "b",
                Some("000"),
                Some("parent"),
                "foreign",
                None,
                false,
                false,
            ),
        ];
        assert_eq!(
            TaskOrdering::sorted(&tasks, TaskSortMode::Manual)
                .iter()
                .map(|task| (task.task_list_id.as_str(), task.id.as_str()))
                .collect::<Vec<_>>(),
            [
                ("a", "first"),
                ("a", "parent"),
                ("a", "child"),
                ("b", "foreign"),
                ("a", "done")
            ]
        );

        let mixed = [
            task(
                "parent",
                "a",
                Some("200"),
                None,
                "parent",
                None,
                false,
                false,
            ),
            task("first", "a", Some("100"), None, "first", None, false, false),
            task("legacy", "a", None, None, "legacy", None, false, false),
        ];
        assert_eq!(
            TaskOrdering::sorted(&mixed, TaskSortMode::Manual)
                .iter()
                .map(|task| task.id.as_str())
                .collect::<Vec<_>>(),
            ["parent", "first", "legacy"]
        );

        let cycle = [
            task("a", "a", Some("1"), Some("b"), "a", None, false, false),
            task("b", "a", Some("2"), Some("a"), "b", None, false, false),
        ];
        assert_eq!(TaskOrdering::sorted(&cycle, TaskSortMode::Manual).len(), 2);

        let deep: Vec<_> = (0..4_000)
            .map(|index| {
                task(
                    &format!("deep-{index}"),
                    "deep",
                    Some(&format!("{index:020}")),
                    (index != 0)
                        .then(|| format!("deep-{}", index - 1))
                        .as_deref(),
                    "deep",
                    None,
                    false,
                    false,
                )
            })
            .collect();
        let sorted = TaskOrdering::sorted(
            &deep.iter().cloned().rev().collect::<Vec<_>>(),
            TaskSortMode::Manual,
        );
        assert_eq!(
            sorted
                .iter()
                .map(|task| task.id.as_str())
                .collect::<Vec<_>>(),
            deep.iter().map(|task| task.id.as_str()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn date_and_natural_title_sort_keep_deterministic_ties_and_completed_last() {
        let dated = [
            task("none", "a", None, None, "None", None, false, false),
            task(
                "later",
                "a",
                None,
                None,
                "Later",
                Some("2026-10-13"),
                false,
                false,
            ),
            task(
                "earlier",
                "a",
                None,
                None,
                "Earlier",
                Some("2026-10-12"),
                false,
                false,
            ),
            task(
                "done",
                "a",
                None,
                None,
                "Done",
                Some("2026-01-01"),
                true,
                false,
            ),
        ];
        assert_eq!(
            TaskOrdering::sorted(&dated, TaskSortMode::Date)
                .iter()
                .map(|task| task.id.as_str())
                .collect::<Vec<_>>(),
            ["earlier", "later", "none", "done"]
        );

        let names = [
            task("b", "a", None, None, "Task 10", None, false, false),
            task("a", "a", None, None, "Task 2", None, false, false),
            task("c", "a", None, None, "Task 2", None, false, false),
        ];
        assert_eq!(
            TaskOrdering::sorted(&names, TaskSortMode::Title)
                .iter()
                .map(|task| task.id.as_str())
                .collect::<Vec<_>>(),
            ["a", "c", "b"]
        );

        let ties = [
            task(
                "same",
                "b",
                None,
                None,
                "Same",
                Some("2026-10-12"),
                false,
                false,
            ),
            task(
                "same",
                "a",
                None,
                None,
                "Same",
                Some("2026-10-12"),
                false,
                false,
            ),
        ];
        assert_eq!(
            TaskOrdering::sorted(&ties, TaskSortMode::Date)
                .iter()
                .map(|task| task.task_list_id.as_str())
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
    }

    #[test]
    fn date_sort_uses_manual_position_only_within_the_same_deadline() {
        let tasks = [
            task(
                "z-first",
                "a",
                Some("100"),
                None,
                "First",
                Some("2026-10-12"),
                false,
                false,
            ),
            task(
                "a-second",
                "a",
                Some("200"),
                None,
                "Second",
                Some("2026-10-12"),
                false,
                false,
            ),
            task(
                "other-day",
                "a",
                Some("010"),
                None,
                "Tomorrow",
                Some("2026-10-13"),
                false,
                false,
            ),
            task(
                "z-undated",
                "a",
                Some("300"),
                None,
                "Undated 1",
                None,
                false,
                false,
            ),
            task(
                "a-undated",
                "a",
                Some("400"),
                None,
                "Undated 2",
                None,
                false,
                false,
            ),
            task(
                "done",
                "a",
                Some("001"),
                None,
                "Done",
                Some("2026-10-12"),
                true,
                false,
            ),
        ];
        let ids = |tasks: &[GoogleTask]| {
            TaskOrdering::sorted(tasks, TaskSortMode::Date)
                .into_iter()
                .map(|task| task.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ids(&tasks),
            [
                "z-first",
                "a-second",
                "other-day",
                "z-undated",
                "a-undated",
                "done"
            ]
        );

        // Model the verified Google move: only the position, never the deadline, changes.
        let mut reordered = tasks.clone();
        reordered[1].position = Some("050".to_owned());
        reordered[4].position = Some("250".to_owned());
        assert_eq!(
            ids(&reordered),
            [
                "a-second",
                "z-first",
                "other-day",
                "a-undated",
                "z-undated",
                "done"
            ]
        );
        assert_eq!(reordered[1].due, tasks[1].due);
        assert_eq!(reordered[4].due, tasks[4].due);
    }

    #[cfg(target_vendor = "apple")]
    #[test]
    fn title_sort_matches_foundation_localized_standard_comparison() {
        use objc2_foundation::{NSComparisonResult, NSString};

        let titles = [
            "Zulu",
            "Ångström",
            "Éclair",
            "eclair",
            "Ель",
            "Ёлка",
            "Task 10",
            "Task 2",
            "План 🗓️",
        ];
        let tasks: Vec<_> = titles
            .iter()
            .enumerate()
            .map(|(index, title)| {
                task(
                    &format!("id-{index:02}"),
                    "a",
                    None,
                    None,
                    title,
                    None,
                    false,
                    false,
                )
            })
            .collect();

        let mut expected = tasks.clone();
        expected.sort_by(|left, right| {
            let left_title = NSString::from_str(&left.title);
            let right_title = NSString::from_str(&right.title);
            match left_title.localizedStandardCompare(&right_title) {
                NSComparisonResult::Ascending => Ordering::Less,
                NSComparisonResult::Same => Ordering::Equal,
                NSComparisonResult::Descending => Ordering::Greater,
            }
            .then_with(|| left.id.cmp(&right.id))
            .then_with(|| left.task_list_id.cmp(&right.task_list_id))
        });

        assert_eq!(
            TaskOrdering::sorted(&tasks, TaskSortMode::Title)
                .iter()
                .map(|task| task.id.as_str())
                .collect::<Vec<_>>(),
            expected
                .iter()
                .map(|task| task.id.as_str())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn sibling_navigation_and_shift_availability_use_list_parent_identity() {
        let parent = task(
            "parent",
            "a",
            Some("200"),
            None,
            "parent",
            None,
            false,
            false,
        );
        let child = task(
            "child",
            "a",
            Some("100"),
            Some("parent"),
            "child",
            None,
            false,
            false,
        );
        let first = task("first", "a", Some("100"), None, "first", None, false, false);
        let moving = task(
            "moving",
            "a",
            Some("200"),
            None,
            "moving",
            None,
            false,
            false,
        );
        let last = task("last", "a", Some("300"), None, "last", None, false, false);
        let other_board = task(
            "child",
            "b",
            Some("000"),
            Some("parent"),
            "foreign",
            None,
            false,
            false,
        );
        let complete = task(
            "complete",
            "a",
            Some("000"),
            None,
            "complete",
            None,
            true,
            false,
        );
        let deleted = task(
            "deleted",
            "a",
            Some("050"),
            None,
            "deleted",
            None,
            false,
            true,
        );
        let tasks = [
            parent.clone(),
            child.clone(),
            first.clone(),
            moving.clone(),
            last.clone(),
            other_board.clone(),
            complete.clone(),
            deleted.clone(),
        ];

        assert_eq!(
            TaskOrdering::siblings(&child, &tasks)
                .iter()
                .map(|task| task.id.as_str())
                .collect::<Vec<_>>(),
            ["child"]
        );
        assert!(TaskOrdering::previous_for_move(&parent, &first, &tasks).is_none());
        assert_eq!(
            TaskOrdering::previous_for_move(&first, &last, &tasks)
                .unwrap()
                .id,
            "moving"
        );
        assert!(TaskOrdering::previous_for_move(&moving, &other_board, &tasks).is_none());

        let availability = ShiftAvailability::new(&tasks);
        assert!(!availability.can_shift(&first, -1));
        assert!(availability.can_shift(&first, 1));
        assert!(availability.can_shift(&moving, -1));
        assert!(!availability.can_shift(&last, 1));
        assert!(!availability.can_shift(&complete, 1));
        assert!(!availability.can_shift(&deleted, 1));
        assert!(!availability.can_shift(&other_board, -1));
        assert_eq!(parent.selection_identity().task_list_id, "a");
    }

    #[test]
    fn date_groups_are_sparse_chronological_and_keep_cross_board_duplicates() {
        let today = date("2026-10-12");
        let tasks = [
            task(
                "later",
                "a",
                None,
                None,
                "later",
                Some("2026-11-01"),
                false,
                false,
            ),
            task(
                "old",
                "b",
                None,
                None,
                "old",
                Some("2026-10-11"),
                false,
                false,
            ),
            task(
                "today-b",
                "a",
                None,
                None,
                "today b",
                Some("2026-10-12"),
                false,
                false,
            ),
            task(
                "today-a",
                "a",
                None,
                None,
                "today a",
                Some("2026-10-12"),
                false,
                false,
            ),
            task(
                "tomorrow",
                "a",
                None,
                None,
                "tomorrow",
                Some("2026-10-13"),
                false,
                false,
            ),
            task("undated", "a", None, None, "undated", None, false, false),
            task(
                "done",
                "a",
                None,
                None,
                "done",
                Some("2026-10-11"),
                true,
                false,
            ),
            task(
                "deleted",
                "a",
                None,
                None,
                "deleted",
                Some("2026-10-10"),
                false,
                true,
            ),
            task(
                "same",
                "a",
                None,
                None,
                "same a",
                Some("2026-10-12"),
                false,
                false,
            ),
            task(
                "same",
                "b",
                None,
                None,
                "same b",
                Some("2026-10-12"),
                false,
                false,
            ),
        ];
        let groups = TaskOrdering::date_groups(&tasks, today);
        assert_eq!(
            groups
                .iter()
                .map(|group| group.id.as_str())
                .collect::<Vec<_>>(),
            [
                "overdue",
                "date:2026-10-12",
                "date:2026-10-13",
                "date:2026-11-01",
                "undated",
                "completed",
            ]
        );
        assert!(groups[0].is_overdue);
        assert!(groups[1].is_today);
        assert_eq!(groups[1].title, "Сегодня");
        assert_eq!(groups[2].title, "Завтра");
        assert_eq!(groups[3].title, "1 ноября 2026");
        assert_eq!(group_ids(&groups)[1].len(), 4);
        assert_eq!(groups.last().unwrap().tasks[0].id, "done");
        let identities: HashSet<_> = groups
            .iter()
            .flat_map(|group| group.tasks.iter().map(|task| task.selection_identity()))
            .collect();
        assert_eq!(identities.len(), tasks.len() - 1);

        let new_year = TaskOrdering::date_groups(
            &[task(
                "next",
                "a",
                None,
                None,
                "next",
                Some("2027-01-01"),
                false,
                false,
            )],
            date("2026-12-31"),
        );
        assert_eq!(new_year[0].title, "Завтра");
        assert!(TaskOrdering::date_groups(&[], today).is_empty());
    }
}
