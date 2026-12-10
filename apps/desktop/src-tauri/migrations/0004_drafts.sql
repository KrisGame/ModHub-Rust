CREATE TABLE build_drafts (
    scope_key TEXT PRIMARY KEY NOT NULL CHECK (
        scope_key = 'standalone'
        OR (length(scope_key) = 44 AND substr(scope_key, 1, 8) = 'profile:')
    ),
    profile_id TEXT UNIQUE REFERENCES profiles(id) ON DELETE CASCADE CHECK (
        (scope_key = 'standalone' AND profile_id IS NULL)
        OR (
            profile_id IS NOT NULL
            AND length(profile_id) = 36
            AND scope_key = 'profile:' || profile_id
        )
    ),
    profile_revision TEXT CHECK (
        (scope_key = 'standalone' AND profile_revision IS NULL)
        OR (
            scope_key != 'standalone'
            AND profile_revision IS NOT NULL
            AND length(profile_revision) = 36
        )
    ),
    schema_version INTEGER NOT NULL CHECK (schema_version >= 1),
    draft_revision TEXT NOT NULL CHECK (length(draft_revision) = 36),
    payload_json TEXT NOT NULL CHECK (
        length(payload_json) <= 262144
        AND json_valid(payload_json)
        AND json_type(payload_json) = 'object'
    ),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;
