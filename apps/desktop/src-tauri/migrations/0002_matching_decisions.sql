CREATE TABLE matching_retention (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    local_enabled INTEGER NOT NULL CHECK (local_enabled IN (0, 1))
) STRICT;

INSERT INTO matching_retention VALUES (1, 1);

CREATE TABLE matching_decisions (
    left_digest BLOB NOT NULL CHECK (length(left_digest) = 32),
    right_digest BLOB NOT NULL CHECK (length(right_digest) = 32),
    generation BLOB NOT NULL CHECK (length(generation) = 16),
    fingerprint BLOB NOT NULL CHECK (length(fingerprint) = 32),
    algorithm INTEGER NOT NULL CHECK (algorithm > 0),
    policy INTEGER NOT NULL CHECK (policy > 0),
    expires INTEGER NOT NULL CHECK (expires > 0),
    decision INTEGER CHECK (decision BETWEEN 1 AND 6),
    seal BLOB CHECK (length(seal) = 32),
    PRIMARY KEY (left_digest, right_digest),
    CHECK (left_digest < right_digest),
    CHECK ((decision IS NULL) = (seal IS NULL))
) STRICT, WITHOUT ROWID;
