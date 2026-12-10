CREATE TABLE downloads (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    parent_job_id TEXT CHECK (parent_job_id IS NULL OR length(parent_job_id) = 36),
    kind TEXT NOT NULL CHECK (kind IN (
        'mod', 'resource_pack', 'shader_pack', 'data_pack', 'world',
        'modpack', 'library', 'asset', 'java', 'icon', 'other'
    )),
    source TEXT NOT NULL CHECK (source IN ('modrinth', 'curseforge', 'local', 'mojang', 'other')),
    pool TEXT NOT NULL DEFAULT 'artifact' CHECK (pool IN ('artifact', 'icon')),
    priority INTEGER NOT NULL DEFAULT 0 CHECK (priority BETWEEN -10 AND 100),
    dedup_key TEXT NOT NULL CHECK (length(trim(dedup_key)) BETWEEN 1 AND 512),
    source_project_id TEXT CHECK (source_project_id IS NULL OR length(trim(source_project_id)) BETWEEN 1 AND 128),
    source_version_id TEXT CHECK (source_version_id IS NULL OR length(trim(source_version_id)) BETWEEN 1 AND 128),
    source_file_id TEXT CHECK (source_file_id IS NULL OR length(trim(source_file_id)) BETWEEN 1 AND 256),
    target_url TEXT NOT NULL CHECK (
        length(target_url) BETWEEN 1 AND 2048
        AND instr(target_url, '?') = 0
        AND instr(target_url, '#') = 0
    ),
    filename TEXT NOT NULL CHECK (length(trim(filename)) BETWEEN 1 AND 256),
    state TEXT NOT NULL CHECK (state IN (
        'queued', 'preparing', 'downloading', 'verifying', 'staged',
        'committing', 'completed', 'paused', 'waiting_for_user',
        'retry_wait', 'cancelled', 'failed', 'recovering'
    )),
    bytes_downloaded INTEGER NOT NULL DEFAULT 0 CHECK (bytes_downloaded >= 0),
    expected_size INTEGER CHECK (expected_size IS NULL OR expected_size >= 0),
    total_bytes INTEGER CHECK (total_bytes IS NULL OR total_bytes >= 0),
    expected_sha256 TEXT CHECK (expected_sha256 IS NULL OR length(expected_sha256) = 64),
    expected_sha1 TEXT CHECK (expected_sha1 IS NULL OR length(expected_sha1) = 40),
    expected_sha512 TEXT CHECK (expected_sha512 IS NULL OR length(expected_sha512) = 128),
    actual_sha256 TEXT CHECK (actual_sha256 IS NULL OR length(actual_sha256) = 64),
    actual_sha1 TEXT CHECK (actual_sha1 IS NULL OR length(actual_sha1) = 40),
    actual_sha512 TEXT CHECK (actual_sha512 IS NULL OR length(actual_sha512) = 128),
    integrity_level TEXT NOT NULL DEFAULT 'none' CHECK (integrity_level IN (
        'none', 'local_fingerprint_only', 'verified_expected_hash'
    )),
    etag TEXT CHECK (etag IS NULL OR length(etag) <= 512),
    last_modified TEXT CHECK (last_modified IS NULL OR length(last_modified) <= 128),
    supports_range INTEGER NOT NULL DEFAULT 0 CHECK (supports_range IN (0, 1)),
    part_rel_path TEXT CHECK (part_rel_path IS NULL OR length(part_rel_path) <= 256),
    artifact_sha256 TEXT CHECK (artifact_sha256 IS NULL OR length(artifact_sha256) = 64),
    retry_count INTEGER NOT NULL DEFAULT 0 CHECK (retry_count >= 0),
    next_retry_at TEXT,
    error_code TEXT,
    error_message_key TEXT,
    error_retryable INTEGER NOT NULL DEFAULT 0 CHECK (error_retryable IN (0, 1)),
    failure_reason TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    completed_at TEXT
) STRICT;

CREATE UNIQUE INDEX idx_downloads_active_dedup
    ON downloads (dedup_key)
    WHERE state NOT IN ('completed', 'cancelled', 'failed', 'waiting_for_user');

CREATE INDEX idx_downloads_state_priority
    ON downloads (state, pool, priority DESC, created_at ASC);

CREATE INDEX idx_downloads_parent_job
    ON downloads (parent_job_id, updated_at DESC);

CREATE TABLE artifact_cache (
    sha256 TEXT PRIMARY KEY NOT NULL CHECK (length(sha256) = 64),
    sha1 TEXT CHECK (sha1 IS NULL OR length(sha1) = 40),
    sha512 TEXT CHECK (sha512 IS NULL OR length(sha512) = 128),
    size_bytes INTEGER NOT NULL CHECK (size_bytes >= 0),
    integrity_level TEXT NOT NULL CHECK (integrity_level IN (
        'local_fingerprint_only', 'verified_expected_hash'
    )),
    source TEXT NOT NULL CHECK (source IN ('modrinth', 'curseforge', 'local', 'mojang', 'other')),
    rel_path TEXT NOT NULL UNIQUE CHECK (length(rel_path) BETWEEN 1 AND 256),
    pin_count INTEGER NOT NULL DEFAULT 0 CHECK (pin_count >= 0),
    last_accessed_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;

CREATE INDEX idx_artifact_cache_lru
    ON artifact_cache (pin_count, last_accessed_at ASC, created_at ASC);

CREATE INDEX idx_artifact_cache_sha1
    ON artifact_cache (sha1)
    WHERE sha1 IS NOT NULL;

CREATE INDEX idx_artifact_cache_sha512
    ON artifact_cache (sha512)
    WHERE sha512 IS NOT NULL;
