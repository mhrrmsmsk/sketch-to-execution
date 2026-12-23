use std::collections::{HashMap, HashSet, VecDeque};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::DomainError;
use crate::ids::TaskId;
use crate::state::TaskStatus;

/// Single executable task node in the execution DAG.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskNode {
    pub id: TaskId,
    pub title: String,
    pub description: String,
    #[serde(default)]
    pub dependencies: Vec<TaskId>,
    #[serde(default)]
    pub expected_outputs: Vec<String>,
    #[serde(default)]
    pub assigned_role: Option<String>,
}

/// Directed acyclic task plan produced by `PlannerAgent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExecutionPlan {
    pub summary: String,
    pub tasks: Vec<TaskNode>,
}

impl ExecutionPlan {
    /// Validates that the plan is non-empty, has unique task IDs, has only known
    /// dependencies, and is strictly acyclic (via Kahn's algorithm).
    pub fn validate(&self) -> Result<(), DomainError> {
        let _ = self.topological_waves()?;
        Ok(())
    }

    /// Validates the DAG and groups task IDs into deterministic topological execution waves.
    pub fn topological_waves(&self) -> Result<Vec<Vec<TaskId>>, DomainError> {
        if self.tasks.is_empty() {
            return Err(DomainError::EmptyPlan);
        }

        let mut known_ids: HashSet<&TaskId> = HashSet::with_capacity(self.tasks.len());
        for task in &self.tasks {
            if !known_ids.insert(&task.id) {
                return Err(DomainError::DuplicateTaskId {
                    task_id: task.id.to_string(),
                });
            }
        }

        let mut indegree: HashMap<&TaskId, usize> = HashMap::with_capacity(self.tasks.len());
        let mut dependents: HashMap<&TaskId, Vec<&TaskId>> = HashMap::with_capacity(self.tasks.len());

        for task in &self.tasks {
            indegree.entry(&task.id).or_insert(0);
            let mut seen_deps: HashSet<&TaskId> = HashSet::new();
            for dep in &task.dependencies {
                if !known_ids.contains(dep) {
                    return Err(DomainError::UnknownDependency {
                        task_id: task.id.to_string(),
                        dependency_id: dep.to_string(),
                    });
                }
                if dep == &task.id {
                    return Err(DomainError::CycleDetected {
                        cycle_nodes: vec![task.id.to_string()],
                    });
                }
                if seen_deps.insert(dep) {
                    dependents.entry(dep).or_default().push(&task.id);
                    if let Some(count) = indegree.get_mut(&task.id) {
                        *count += 1;
                    }
                }
            }
        }

        let mut current_wave: Vec<&TaskId> = indegree
            .iter()
            .filter_map(|(id, &deg)| (deg == 0).then_some(*id))
            .collect();
        current_wave.sort();

        let mut waves: Vec<Vec<TaskId>> = Vec::new();
        let mut visited_count = 0usize;

        while !current_wave.is_empty() {
            let mut next_wave: Vec<&TaskId> = Vec::new();
            let mut wave_ids: Vec<TaskId> = Vec::with_capacity(current_wave.len());

            for node in current_wave {
                visited_count += 1;
                wave_ids.push(node.clone());
                if let Some(children) = dependents.get(node) {
                    for &child in children {
                        if let Some(deg) = indegree.get_mut(child) {
                            *deg -= 1;
                            if *deg == 0 {
                                next_wave.push(child);
                            }
                        }
                    }
                }
            }

            waves.push(wave_ids);
            next_wave.sort();
            current_wave = next_wave;
        }

        if visited_count != self.tasks.len() {
            let mut cycle_nodes: Vec<String> = indegree
                .iter()
                .filter_map(|(id, &deg)| (deg > 0).then_some(id.to_string()))
                .collect();
            cycle_nodes.sort();
            return Err(DomainError::CycleDetected { cycle_nodes });
        }

        Ok(waves)
    }

    /// Returns all `Pending` tasks whose dependencies have all reached `Completed`, sorted by `TaskId`.
    #[must_use]
    pub fn ready_tasks(&self, statuses: &HashMap<TaskId, TaskStatus>) -> Vec<&TaskNode> {
        let mut ready: Vec<&TaskNode> = self
            .tasks
            .iter()
            .filter(|task| {
                let status = statuses.get(&task.id).copied().unwrap_or(TaskStatus::Pending);
                status == TaskStatus::Pending
                    && task
                        .dependencies
                        .iter()
                        .all(|dep| statuses.get(dep).copied() == Some(TaskStatus::Completed))
            })
            .collect();
        ready.sort_by(|a, b| a.id.cmp(&b.id));
        ready
    }

    /// Computes the set of `root_ids` plus every task that transitively depends on them.
    #[must_use]
    pub fn dependents_closure(&self, root_ids: &[TaskId]) -> HashSet<TaskId> {
        let mut reverse: HashMap<&TaskId, Vec<&TaskId>> = HashMap::new();
        let mut known: HashSet<&TaskId> = HashSet::new();
        for task in &self.tasks {
            known.insert(&task.id);
            for dep in &task.dependencies {
                reverse.entry(dep).or_default().push(&task.id);
            }
        }

        let mut closure: HashSet<TaskId> = HashSet::new();
        let mut queue: VecDeque<TaskId> = VecDeque::new();
        for root in root_ids {
            if known.contains(root) && closure.insert(root.clone()) {
                queue.push_back(root.clone());
            }
        }

        while let Some(current) = queue.pop_front() {
            if let Some(children) = reverse.get(&current) {
                for &child in children {
                    if closure.insert(child.clone()) {
                        queue.push_back(child.clone());
                    }
                }
            }
        }

        closure
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, deps: &[&str]) -> TaskNode {
        TaskNode {
            id: TaskId::new(id),
            title: format!("Task {id}"),
            description: format!("Execute {id}"),
            dependencies: deps.iter().map(|d| TaskId::new(*d)).collect(),
            expected_outputs: vec![format!("{id}.out")],
            assigned_role: None,
        }
    }

    #[test]
    fn diamond_dag_produces_expected_waves() {
        let plan = ExecutionPlan {
            summary: "diamond".to_owned(),
            tasks: vec![
                node("t1", &[]),
                node("t2a", &["t1"]),
                node("t2b", &["t1"]),
                node("t3", &["t2a", "t2b"]),
            ],
        };

        let waves = plan.topological_waves();
        assert_eq!(
            waves,
            Ok(vec![
                vec![TaskId::new("t1")],
                vec![TaskId::new("t2a"), TaskId::new("t2b")],
                vec![TaskId::new("t3")],
            ])
        );
    }

    #[test]
    fn rejects_empty_duplicate_unknown_and_cyclic_plans() {
        let empty = ExecutionPlan {
            summary: "empty".to_owned(),
            tasks: vec![],
        };
        assert_eq!(empty.validate(), Err(DomainError::EmptyPlan));

        let dup = ExecutionPlan {
            summary: "dup".to_owned(),
            tasks: vec![node("a", &[]), node("a", &[])],
        };
        assert!(matches!(dup.validate(), Err(DomainError::DuplicateTaskId { .. })));

        let unknown = ExecutionPlan {
            summary: "unknown".to_owned(),
            tasks: vec![node("a", &["missing"])],
        };
        assert!(matches!(
            unknown.validate(),
            Err(DomainError::UnknownDependency { .. })
        ));

        let self_cycle = ExecutionPlan {
            summary: "self".to_owned(),
            tasks: vec![node("a", &["a"])],
        };
        assert!(matches!(
            self_cycle.validate(),
            Err(DomainError::CycleDetected { .. })
        ));

        let two_cycle = ExecutionPlan {
            summary: "2-cycle".to_owned(),
            tasks: vec![node("a", &["b"]), node("b", &["a"])],
        };
        assert!(matches!(
            two_cycle.validate(),
            Err(DomainError::CycleDetected { cycle_nodes })
            if cycle_nodes == vec!["a".to_owned(), "b".to_owned()]
        ));

        let three_cycle = ExecutionPlan {
            summary: "3-cycle".to_owned(),
            tasks: vec![
                node("root", &[]),
                node("a", &["root", "c"]),
                node("b", &["a"]),
                node("c", &["b"]),
            ],
        };
        assert!(matches!(
            three_cycle.validate(),
            Err(DomainError::CycleDetected { cycle_nodes })
            if cycle_nodes == vec!["a".to_owned(), "b".to_owned(), "c".to_owned()]
        ));
    }

    #[test]
    fn computes_dependents_closure_and_ready_tasks() {
        let plan = ExecutionPlan {
            summary: "diamond".to_owned(),
            tasks: vec![
                node("t1", &[]),
                node("t2a", &["t1"]),
                node("t2b", &["t1"]),
                node("t3", &["t2a", "t2b"]),
            ],
        };

        let closure = plan.dependents_closure(&[TaskId::new("t2a")]);
        assert!(closure.contains(&TaskId::new("t2a")));
        assert!(closure.contains(&TaskId::new("t3")));
        assert!(!closure.contains(&TaskId::new("t1")));
        assert!(!closure.contains(&TaskId::new("t2b")));

        let mut statuses = HashMap::new();
        statuses.insert(TaskId::new("t1"), TaskStatus::Completed);
        statuses.insert(TaskId::new("t2a"), TaskStatus::Pending);
        statuses.insert(TaskId::new("t2b"), TaskStatus::Pending);
        statuses.insert(TaskId::new("t3"), TaskStatus::Pending);

        let ready: Vec<&str> = plan
            .ready_tasks(&statuses)
            .into_iter()
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(ready, vec!["t2a", "t2b"]);
    }
}
