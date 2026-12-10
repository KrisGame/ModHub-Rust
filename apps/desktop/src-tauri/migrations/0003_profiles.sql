CREATE TABLE profiles (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    name TEXT NOT NULL CHECK (length(trim(name)) BETWEEN 1 AND 80),
    description TEXT NOT NULL DEFAULT '' CHECK (length(description) <= 500),
    icon TEXT CHECK (icon IS NULL OR length(trim(icon)) BETWEEN 1 AND 128),
    game_version TEXT NOT NULL CHECK (length(trim(game_version)) BETWEEN 1 AND 64),
    loader_family TEXT NOT NULL CHECK (loader_family IN ('vanilla', 'fabric', 'forge', 'neo_forge', 'quilt')),
    loader_version TEXT CHECK (loader_version IS NULL OR length(trim(loader_version)) BETWEEN 1 AND 64),
    java_selection TEXT CHECK (java_selection IS NULL OR length(trim(java_selection)) BETWEEN 1 AND 128),
    jvm_memory_mb INTEGER CHECK (jvm_memory_mb IS NULL OR jvm_memory_mb BETWEEN 256 AND 131072),
    jvm_args_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(jvm_args_json) AND json_type(jvm_args_json) = 'array'),
    resolution_width INTEGER CHECK (resolution_width IS NULL OR resolution_width BETWEEN 320 AND 15360),
    resolution_height INTEGER CHECK (resolution_height IS NULL OR resolution_height BETWEEN 240 AND 8640),
    account_ref TEXT CHECK (account_ref IS NULL OR length(trim(account_ref)) BETWEEN 1 AND 128),
    state TEXT NOT NULL CHECK (state IN ('draft', 'ready', 'installing', 'running', 'needs_repair', 'archived', 'deleting')),
    revision TEXT NOT NULL CHECK (length(revision) = 36),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    last_played_at TEXT,
    playtime_seconds INTEGER NOT NULL DEFAULT 0 CHECK (playtime_seconds >= 0),
    CHECK ((resolution_width IS NULL) = (resolution_height IS NULL)),
    CHECK (loader_family != 'vanilla' OR loader_version IS NULL)
) STRICT;

CREATE INDEX idx_profiles_state_updated ON profiles (state, updated_at DESC);
