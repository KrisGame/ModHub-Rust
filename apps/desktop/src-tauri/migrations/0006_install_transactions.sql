CREATE TABLE install_transactions (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    schema_version INTEGER NOT NULL CHECK (schema_version = 1),
    profile_id TEXT NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
    job_id TEXT CHECK (job_id IS NULL OR length(job_id) = 36),
    source_revision TEXT NOT NULL CHECK (length(source_revision) = 36),
    target_revision TEXT NOT NULL CHECK (length(target_revision) = 36),
    source_profile_state TEXT NOT NULL CHECK (source_profile_state IN ('draft', 'ready', 'needs_repair')),
    plan_revision TEXT NOT NULL CHECK (length(plan_revision) = 36),
    plan_fingerprint TEXT NOT NULL CHECK (length(plan_fingerprint) = 64),
    datapack_world TEXT CHECK (datapack_world IS NULL OR length(trim(datapack_world)) BETWEEN 1 AND 256),
    state TEXT NOT NULL CHECK (state IN (
        'preparing', 'downloading', 'verifying', 'backing_up', 'applying',
        'committing', 'completed', 'rolling_back', 'rolled_back',
        'cancelled', 'failed', 'needs_repair'
    )),
    commit_stage TEXT NOT NULL DEFAULT 'not_started' CHECK (commit_stage IN (
        'not_started', 'fs_applied', 'lockfile_committed', 'sqlite_committed', 'finalized'
    )),
    lockfile_committed INTEGER NOT NULL DEFAULT 0 CHECK (lockfile_committed IN (0, 1)),
    sqlite_committed INTEGER NOT NULL DEFAULT 0 CHECK (sqlite_committed IN (0, 1)),
    lockfile_had_previous INTEGER NOT NULL DEFAULT 0 CHECK (lockfile_had_previous IN (0, 1)),
    lockfile_backup_rel_path TEXT CHECK (lockfile_backup_rel_path IS NULL OR length(lockfile_backup_rel_path) <= 512),
    lockfile_backup_sha256 TEXT CHECK (lockfile_backup_sha256 IS NULL OR length(lockfile_backup_sha256) = 64),
    error_code TEXT,
    error_message_key TEXT,
    blocked_reason_json TEXT CHECK (blocked_reason_json IS NULL OR json_valid(blocked_reason_json)),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    completed_at TEXT
) STRICT;

CREATE INDEX idx_install_transactions_profile_state
    ON install_transactions (profile_id, state, updated_at DESC);

CREATE INDEX idx_install_transactions_active
    ON install_transactions (state, updated_at DESC)
    WHERE state NOT IN ('completed', 'rolled_back', 'cancelled', 'failed');

CREATE TABLE install_transaction_ops (
    tx_id TEXT NOT NULL REFERENCES install_transactions(id) ON DELETE CASCADE,
    op_index INTEGER NOT NULL CHECK (op_index >= 0),
    action_kind TEXT NOT NULL CHECK (action_kind IN (
        'install', 'keep', 'upgrade', 'downgrade', 'replace', 'remove'
    )),
    op_state TEXT NOT NULL CHECK (op_state IN (
        'pending', 'artifact_ready', 'backed_up', 'staged', 'applied', 'rolled_back', 'failed'
    )),
    content_kind TEXT NOT NULL CHECK (length(trim(content_kind)) BETWEEN 1 AND 64),
    target_project_json TEXT CHECK (target_project_json IS NULL OR json_valid(target_project_json)),
    target_version_json TEXT CHECK (target_version_json IS NULL OR json_valid(target_version_json)),
    target_file_id_json TEXT CHECK (target_file_id_json IS NULL OR json_valid(target_file_id_json)),
    target_version_number TEXT CHECK (target_version_number IS NULL OR length(target_version_number) <= 128),
    target_provenance_json TEXT CHECK (target_provenance_json IS NULL OR json_valid(target_provenance_json)),
    installed_entry_id TEXT CHECK (installed_entry_id IS NULL OR length(installed_entry_id) <= 256),
    installed_origin TEXT CHECK (installed_origin IS NULL OR installed_origin IN ('managed', 'manual', 'unknown')),
    installed_pin TEXT CHECK (installed_pin IS NULL OR installed_pin IN ('none', 'version', 'file')),
    explicit INTEGER NOT NULL DEFAULT 0 CHECK (explicit IN (0, 1)),
    source_rel_path TEXT CHECK (source_rel_path IS NULL OR length(source_rel_path) <= 512),
    target_rel_path TEXT CHECK (target_rel_path IS NULL OR length(target_rel_path) <= 512),
    staged_rel_path TEXT CHECK (staged_rel_path IS NULL OR length(staged_rel_path) <= 512),
    backup_rel_path TEXT CHECK (backup_rel_path IS NULL OR length(backup_rel_path) <= 512),
    download_id TEXT CHECK (download_id IS NULL OR length(download_id) = 36),
    expected_size INTEGER CHECK (expected_size IS NULL OR expected_size >= 0),
    expected_sha256 TEXT CHECK (expected_sha256 IS NULL OR length(expected_sha256) = 64),
    expected_sha1 TEXT CHECK (expected_sha1 IS NULL OR length(expected_sha1) = 40),
    expected_sha512 TEXT CHECK (expected_sha512 IS NULL OR length(expected_sha512) = 128),
    actual_size INTEGER CHECK (actual_size IS NULL OR actual_size >= 0),
    actual_sha256 TEXT CHECK (actual_sha256 IS NULL OR length(actual_sha256) = 64),
    actual_sha1 TEXT CHECK (actual_sha1 IS NULL OR length(actual_sha1) = 40),
    actual_sha512 TEXT CHECK (actual_sha512 IS NULL OR length(actual_sha512) = 128),
    integrity_level TEXT CHECK (integrity_level IS NULL OR integrity_level IN (
        'none', 'local_fingerprint_only', 'verified_expected_hash'
    )),
    backup_size INTEGER CHECK (backup_size IS NULL OR backup_size >= 0),
    backup_sha256 TEXT CHECK (backup_sha256 IS NULL OR length(backup_sha256) = 64),
    PRIMARY KEY (tx_id, op_index)
) STRICT;
