use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Configurable worker role profile persisted in PostgreSQL and assigned to DAG tasks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkerProfile {
    pub id: Uuid,
    pub name: String,
    pub role_key: String,
    pub description: String,
    pub system_prompt: String,
    #[serde(default)]
    pub model_override: Option<String>,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    pub max_steps: usize,
    #[serde(default)]
    pub is_dynamic: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl WorkerProfile {
    /// Returns the three default worker profiles seeded when `worker_profiles` is empty.
    #[must_use]
    pub fn default_seeds() -> Vec<Self> {
        let now = Utc::now();
        let all_tools = vec![
            "read_file".to_owned(),
            "write_file".to_owned(),
            "list_dir".to_owned(),
            "run_command".to_owned(),
        ];

        vec![
            Self {
                id: Uuid::now_v7(),
                name: "Fullstack Builder".to_owned(),
                role_key: "fullstack_builder".to_owned(),
                description:
                    "End-to-end engineer capable of building backend APIs, database layers, frontend UIs, and integration tests."
                        .to_owned(),
                system_prompt:
                    "Act as a pragmatic fullstack engineer. Keep API contracts, database schemas, and frontend views tightly aligned, and verify builds/tests before completing."
                        .to_owned(),
                model_override: None,
                allowed_tools: all_tools.clone(),
                max_steps: 25,
                is_dynamic: false,
                created_at: now,
                updated_at: now,
            },
            Self {
                id: Uuid::now_v7(),
                name: "Backend Engineer".to_owned(),
                role_key: "backend_dev".to_owned(),
                description:
                    "Specializes in server architecture, REST/gRPC APIs, migrations, domain logic, and automated tests."
                        .to_owned(),
                system_prompt:
                    "Act as a senior backend engineer. Focus on clean modular architecture, strict input validation, safe error handling, database integrity, and passing build/test checks."
                        .to_owned(),
                model_override: None,
                allowed_tools: all_tools.clone(),
                max_steps: 25,
                is_dynamic: false,
                created_at: now,
                updated_at: now,
            },
            Self {
                id: Uuid::now_v7(),
                name: "Frontend Engineer".to_owned(),
                role_key: "frontend_dev".to_owned(),
                description:
                    "Specializes in responsive UI components, client-side state, API integration, and accessible styling."
                        .to_owned(),
                system_prompt:
                    "Act as a senior frontend engineer. Craft clean, accessible, responsive UI code with clear state handling and accurate API integration."
                        .to_owned(),
                model_override: None,
                allowed_tools: all_tools,
                max_steps: 25,
                is_dynamic: false,
                created_at: now,
                updated_at: now,
            },
        ]
    }
}
