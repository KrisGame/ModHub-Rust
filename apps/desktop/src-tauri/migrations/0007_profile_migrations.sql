CREATE TABLE install_transaction_migrations (
    tx_id TEXT PRIMARY KEY NOT NULL REFERENCES install_transactions(id) ON DELETE CASCADE,
    backup_id TEXT NOT NULL CHECK (length(backup_id) = 36),
    source_game_version TEXT NOT NULL CHECK (length(trim(source_game_version)) BETWEEN 1 AND 64),
    source_loader_family TEXT NOT NULL CHECK (source_loader_family IN ('vanilla', 'fabric', 'forge', 'neo_forge', 'quilt')),
    source_loader_version TEXT CHECK (source_loader_version IS NULL OR length(trim(source_loader_version)) BETWEEN 1 AND 64),
    target_game_version TEXT NOT NULL CHECK (length(trim(target_game_version)) BETWEEN 1 AND 64),
    target_loader_family TEXT NOT NULL CHECK (target_loader_family IN ('vanilla', 'fabric', 'forge', 'neo_forge', 'quilt')),
    target_loader_version TEXT CHECK (target_loader_version IS NULL OR length(trim(target_loader_version)) BETWEEN 1 AND 64),
    backup_manifest_rel_path TEXT CHECK (backup_manifest_rel_path IS NULL OR length(trim(backup_manifest_rel_path)) BETWEEN 1 AND 512),
    backup_manifest_sha256 TEXT CHECK (backup_manifest_sha256 IS NULL OR length(backup_manifest_sha256) = 64),
    CHECK (source_loader_family != 'vanilla' OR source_loader_version IS NULL),
    CHECK (target_loader_family != 'vanilla' OR target_loader_version IS NULL)
) STRICT;

CREATE TABLE profile_backups (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    profile_id TEXT NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
    tx_id TEXT REFERENCES install_transactions(id) ON DELETE SET NULL,
    profile_revision TEXT NOT NULL CHECK (length(profile_revision) = 36),
    reason TEXT NOT NULL CHECK (reason IN ('profile_migration', 'manual', 'pre_restore')),
    source_game_version TEXT NOT NULL CHECK (length(trim(source_game_version)) BETWEEN 1 AND 64),
    source_loader_family TEXT NOT NULL CHECK (source_loader_family IN ('vanilla', 'fabric', 'forge', 'neo_forge', 'quilt')),
    source_loader_version TEXT CHECK (source_loader_version IS NULL OR length(trim(source_loader_version)) BETWEEN 1 AND 64),
    target_game_version TEXT CHECK (target_game_version IS NULL OR length(trim(target_game_version)) BETWEEN 1 AND 64),
    target_loader_family TEXT CHECK (target_loader_family IS NULL OR target_loader_family IN ('vanilla', 'fabric', 'forge', 'neo_forge', 'quilt')),
    target_loader_version TEXT CHECK (target_loader_version IS NULL OR length(trim(target_loader_version)) BETWEEN 1 AND 64),
    manifest_rel_path TEXT NOT NULL CHECK (length(trim(manifest_rel_path)) BETWEEN 1 AND 512),
    manifest_sha256 TEXT NOT NULL CHECK (length(manifest_sha256) = 64),
    file_count INTEGER NOT NULL CHECK (file_count >= 0),
    total_bytes INTEGER NOT NULL CHECK (total_bytes >= 0),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    CHECK (source_loader_family != 'vanilla' OR source_loader_version IS NULL),
    CHECK (target_loader_family IS NULL OR target_loader_family != 'vanilla' OR target_loader_version IS NULL)
) STRICT;

CREATE INDEX idx_profile_backups_profile_created
    ON profile_backups (profile_id, created_at DESC);
