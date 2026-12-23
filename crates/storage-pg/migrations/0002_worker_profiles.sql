CREATE TABLE IF NOT EXISTS worker_profiles (
    id UUID PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    role_key TEXT NOT NULL,
    description TEXT NOT NULL,
    system_prompt TEXT NOT NULL,
    model_override TEXT,
    allowed_tools JSONB NOT NULL DEFAULT '[]'::jsonb,
    max_steps INTEGER NOT NULL DEFAULT 25,
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_worker_profiles_role_key ON worker_profiles(role_key);
