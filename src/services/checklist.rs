//! Project reminders as a preorder outline; no GPUI or I/O dependencies.

use serde::{Deserialize, Serialize};

pub(crate) const MAX_DEPTH: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Task {
    pub label: String,
    #[serde(default)]
    pub done: bool,
    #[serde(default)]
    pub depth: usize,
    #[serde(default)]
    pub collapsed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Section {
    pub label: String,
    #[serde(default)]
    pub collapsed: bool,
    #[serde(default)]
    pub tasks: Vec<Task>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Checklist {
    pub sections: Vec<Section>,
}

impl Checklist {
    /// Incomplete leaf tasks across every section, matching per-subtree progress.
    pub(crate) fn open_count(&self) -> usize {
        self.sections
            .iter()
            .flat_map(|s| {
                s.tasks.iter().enumerate().filter(|&(i, t)| {
                    !t.done && s.tasks.get(i + 1).is_none_or(|n| n.depth <= t.depth)
                })
            })
            .count()
    }
}

impl Default for Checklist {
    fn default() -> Self {
        Self {
            sections: vec![Section::new("Workspace".into())],
        }
    }
}

impl Section {
    pub fn new(label: String) -> Self {
        Self {
            label,
            collapsed: false,
            tasks: Vec::new(),
        }
    }

    pub fn subtree_end(&self, index: usize) -> usize {
        let Some(task) = self.tasks.get(index) else {
            return self.tasks.len();
        };
        (index + 1..self.tasks.len())
            .find(|&n| self.tasks[n].depth <= task.depth)
            .unwrap_or(self.tasks.len())
    }

    pub fn visible(&self) -> Vec<usize> {
        let mut rows = Vec::new();
        let mut i = 0;
        while !self.collapsed && i < self.tasks.len() {
            rows.push(i);
            i = if self.tasks[i].collapsed {
                self.subtree_end(i)
            } else {
                i + 1
            };
        }
        rows
    }

    /// Computes `(done_leaves, total_leaves)` for every task in one O(N) reverse pass.
    pub fn progress_all(&self) -> Vec<(usize, usize)> {
        let mut out = vec![(0, 0); self.tasks.len()];
        let mut stack: Vec<(usize, usize, usize)> = Vec::with_capacity(MAX_DEPTH + 1);
        for (i, t) in self.tasks.iter().enumerate().rev() {
            let (mut done, mut total) = (0, 0);
            while let Some((_, d, n)) = stack.pop_if(|(depth, _, _)| *depth > t.depth) {
                done += d;
                total += n;
            }
            out[i] = (done, total);
            stack.push((
                t.depth,
                if total == 0 {
                    usize::from(t.done)
                } else {
                    done
                },
                total.max(1),
            ));
        }
        out
    }

    pub fn toggle(&mut self, index: usize) {
        let Some(task) = self.tasks.get(index) else {
            return;
        };
        let done = !task.done;
        let end = self.subtree_end(index);
        self.tasks[index..end]
            .iter_mut()
            .for_each(|t| t.done = done);
        self.refresh_parents();
    }

    pub fn add(&mut self, label: String, parent: Option<usize>) -> usize {
        let (index, depth) = parent
            .filter(|&i| self.tasks.get(i).is_some_and(|t| t.depth < MAX_DEPTH))
            .map_or((self.tasks.len(), 0), |i| {
                self.tasks[i].collapsed = false;
                (self.subtree_end(i), self.tasks[i].depth + 1)
            });
        self.collapsed = false;
        self.tasks.insert(
            index,
            Task {
                label,
                done: false,
                depth,
                collapsed: false,
            },
        );
        self.refresh_parents();
        index
    }

    pub fn remove(&mut self, index: usize) {
        if index < self.tasks.len() {
            let end = self.subtree_end(index);
            self.tasks.drain(index..end);
            self.refresh_parents();
        }
    }

    fn indent_anchor(&self, index: usize, outdent: bool) -> Option<(usize, usize)> {
        let depth = self.tasks.get(index)?.depth;
        let end = self.subtree_end(index);
        if outdent {
            let parent =
                (depth > 0).then(|| (0..index).rev().find(|&i| self.tasks[i].depth < depth))??;
            Some((parent, end))
        } else {
            let prev = (0..index).rev().find(|&i| self.tasks[i].depth <= depth)?;
            (self.tasks[prev].depth == depth
                && self.tasks[index..end].iter().all(|t| t.depth < MAX_DEPTH))
            .then_some((prev, end))
        }
    }

    pub fn can_indent(&self, index: usize, outdent: bool) -> bool {
        self.indent_anchor(index, outdent).is_some()
    }

    /// Reparent the entire subtree, keeping later siblings under their original parent.
    pub fn indent(&mut self, index: usize, outdent: bool) -> Option<usize> {
        let (anchor, end) = self.indent_anchor(index, outdent)?;
        let next = if outdent {
            let dest = self.subtree_end(anchor);
            let mut moved: Vec<_> = self.tasks.drain(index..end).collect();
            moved.iter_mut().for_each(|t| t.depth -= 1);
            let pos = dest - moved.len();
            self.tasks.splice(pos..pos, moved);
            pos
        } else {
            self.tasks[anchor].collapsed = false;
            self.tasks[index..end].iter_mut().for_each(|t| t.depth += 1);
            index
        };
        self.refresh_parents();
        Some(next)
    }

    pub fn normalize(&mut self) {
        let mut prev = 0;
        for (i, task) in self.tasks.iter_mut().enumerate() {
            task.depth = if i == 0 {
                0
            } else {
                task.depth.min(prev + 1).min(MAX_DEPTH)
            };
            prev = task.depth;
        }
        self.refresh_parents();
    }

    fn refresh_parents(&mut self) {
        let mut stack: Vec<(usize, bool)> = Vec::with_capacity(MAX_DEPTH + 1);
        for task in self.tasks.iter_mut().rev() {
            let (mut has_child, mut all_done) = (false, true);
            while let Some((_, done)) = stack.pop_if(|(d, _)| *d > task.depth) {
                has_child = true;
                all_done &= done;
            }
            if has_child {
                task.done = all_done;
            }
            stack.push((task.depth, task.done));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outline() -> Section {
        let mut s = Section::new("Synthetic".into());
        for (label, parent) in [
            ("Parent", None),
            ("First", Some(0)),
            ("Second", Some(0)),
            ("Sibling", None),
        ] {
            s.add(label.into(), parent);
        }
        s
    }

    #[test]
    fn completion_and_collapse_follow_the_tree() {
        let mut s = outline();
        s.toggle(1);
        assert_eq!(s.progress_all()[0], (1, 2));
        assert!(!s.tasks[0].done);
        s.toggle(2);
        assert!(s.tasks[0].done);
        s.toggle(0);
        assert!(s.tasks.iter().all(|t| !t.done));
        s.tasks[0].collapsed = true;
        assert_eq!(s.visible(), [0, 3]);
        s.add("Third".into(), Some(0));
        assert_eq!(s.visible(), [0, 1, 2, 3, 4]);
    }

    #[test]
    fn outdent_preserves_later_siblings_and_moves_the_whole_subtree() {
        let mut s = outline();
        s.add("Grandchild".into(), Some(1));
        assert_eq!(s.indent(1, true), Some(2));
        let pairs: Vec<_> = s
            .tasks
            .iter()
            .map(|t| (t.label.as_str(), t.depth))
            .collect();
        assert_eq!(
            pairs,
            [
                ("Parent", 0),
                ("Second", 1),
                ("First", 0),
                ("Grandchild", 1),
                ("Sibling", 0)
            ]
        );
        assert_eq!(s.indent(2, false), Some(2));
        assert_eq!(s.tasks[3].depth, 2);
        s.remove(2);
        let labels: Vec<_> = s.tasks.iter().map(|t| t.label.as_str()).collect();
        assert_eq!(labels, ["Parent", "Second", "Sibling"]);
    }

    #[test]
    fn invalid_depths_are_repaired_and_indent_is_bounded() {
        let mut s = outline();
        s.tasks[0].depth = 99;
        s.tasks[1].depth = 99;
        s.normalize();
        assert_eq!((s.tasks[0].depth, s.tasks[1].depth), (0, 1));
        assert_eq!((s.indent(0, false), s.indent(0, true)), (None, None));
        for i in 0..MAX_DEPTH {
            s.add(format!("Level {i}"), Some(i));
        }
        s.normalize();
        assert!(s.tasks.iter().all(|t| t.depth <= MAX_DEPTH));
    }

    #[test]
    fn open_count_counts_only_incomplete_leaf_tasks_across_sections() {
        let mut first = outline();
        let mut second = Section::new("Second".into());
        second.add("Follow-up".into(), None);
        let mut checklist = Checklist {
            sections: vec![first.clone(), second],
        };
        assert_eq!(checklist.open_count(), 4);
        first.toggle(1);
        checklist.sections[0] = first;
        assert_eq!(checklist.open_count(), 3);
        checklist.sections[0].toggle(2);
        assert_eq!(checklist.open_count(), 2);
        checklist.sections[0].toggle(3);
        checklist.sections[1].toggle(0);
        assert_eq!(checklist.open_count(), 0);
    }
}
