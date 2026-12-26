-- A library as the version with migration 11 wrote it. Every column of the first film has a value.
CREATE TABLE `migrations` (`id` integer primary key autoincrement not null, `migration` varchar not null, `batch` integer not null);
INSERT INTO migrations (batch, migration) VALUES
    (1, '2026_12_22_000001_create_library_roots'),
    (1, '2026_12_22_000002_create_jobs'),
    (1, '2026_12_22_000003_create_editions'),
    (1, '2026_12_23_000004_identify_worker_claims'),
    (1, '2026_12_23_000005_track_availability'),
    (1, '2026_12_23_000006_track_discovery'),
    (1, '2026_12_24_000007_record_publications'),
    (1, '2026_12_24_000008_limit_library_checks'),
    (1, '2026_12_24_000009_record_decisions'),
    (1, '2026_12_24_000010_queue_online_search'),
    (1, '2026_12_24_000011_time_with_ai');
CREATE TABLE `library_roots` (`id` integer primary key autoincrement not null, `path` blob not null);
CREATE UNIQUE INDEX `library_roots_path_unique` on `library_roots` (`path`);
CREATE TABLE preferences (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        targets TEXT NOT NULL,
        check_version INTEGER NOT NULL DEFAULT 1
    , check_limit INTEGER NOT NULL DEFAULT 1
        CHECK (typeof(check_limit) = 'integer' AND check_limit > 0), ai_stopped TEXT);
CREATE TABLE editions (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        root_id INTEGER NOT NULL REFERENCES library_roots(id) ON DELETE CASCADE,
        path BLOB NOT NULL UNIQUE,
        title TEXT NOT NULL,
        season INTEGER,
        episode INTEGER,
        ambiguous INTEGER NOT NULL,
        fingerprint BLOB NOT NULL,
        generation INTEGER NOT NULL DEFAULT 0,
        state TEXT NOT NULL DEFAULT 'idle' CHECK
            (state IN ('idle', 'queued', 'checking', 'paused', 'blocked', 'done')),
        error TEXT,
        audio TEXT,
        results TEXT,
        previews BLOB
    , worker_pid INTEGER, unavailable INTEGER NOT NULL DEFAULT 0, source_retry BLOB, source_summary TEXT, revision TEXT, plex_edition TEXT, speech BLOB, needs TEXT, search_request TEXT, ai TEXT CHECK
            (ai IN ('waiting', 'running', 'away', 'paused', 'failed')), ai_error TEXT);
CREATE INDEX editions_root ON editions(root_id);
CREATE VIEW current_checks AS
        SELECT id, root_id, path, generation, revision, previews, plex_edition FROM editions
        WHERE state='done' AND unavailable=0 AND revision IS NOT NULL
          AND ambiguous=0 AND (episode IS NULL)=(season IS NULL);
CREATE TABLE publications (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        edition_id INTEGER NOT NULL REFERENCES editions(id) ON DELETE CASCADE,
        generation INTEGER NOT NULL,
        target TEXT NOT NULL,
        source BLOB NOT NULL,
        proposal TEXT NOT NULL,
        revision TEXT NOT NULL,
        destination BLOB NOT NULL,
        digest BLOB NOT NULL,
        token TEXT NOT NULL UNIQUE,
        identity TEXT,
        previous INTEGER REFERENCES publications(id),
        state TEXT NOT NULL CHECK (state IN
            ('writing','saved','unverified','undoing','undone','backup','blocked')),
        local INTEGER NOT NULL,
        detail TEXT,
        plex_item TEXT,
        refresh TEXT CHECK (refresh IN ('pending','failed','sent'))
    );
CREATE INDEX publication_history ON publications(edition_id, target, id);
CREATE TRIGGER keep_interrupted_publications BEFORE DELETE ON editions
        WHEN EXISTS (SELECT 1 FROM publications
            WHERE edition_id = OLD.id AND state IN ('writing','undoing'))
        BEGIN SELECT RAISE(ABORT, 'Verify interrupted saves before removing this edition.'); END;
CREATE VIEW skipped_editions AS SELECT id FROM editions
        WHERE json_extract(needs, '$.nothing') OR (needs IS NOT NULL AND NOT EXISTS (
            SELECT 1 FROM json_each((SELECT targets FROM preferences)) AS target
            WHERE json_extract(needs, '$.languages.' || target.value) IS NOT 0));
CREATE TABLE left_as_is (
        edition_id INTEGER NOT NULL REFERENCES editions(id) ON DELETE CASCADE,
        generation INTEGER NOT NULL,
        target TEXT
    );
CREATE UNIQUE INDEX left_result ON left_as_is(edition_id, IFNULL(target, ''));
CREATE TABLE separate_films (series TEXT PRIMARY KEY);
CREATE TABLE transcripts (
        edition_id INTEGER PRIMARY KEY REFERENCES editions(id) ON DELETE CASCADE,
        key BLOB NOT NULL,
        phrases BLOB NOT NULL
    );

INSERT INTO preferences (id, targets, check_version) VALUES (1, '["English"]', 12);
INSERT INTO library_roots (id, path) VALUES (3, X'2F66696C6D73'), (5, X'2F73686F7773');
INSERT INTO editions VALUES
    (4, 3, X'2F66696C6D732F41FF2E6D6B76', 'A', NULL, NULL, 0, X'00FF01', 7, 'done', NULL, 'Audio 1 of 1',
        '[]', CAST(printf('%.*c', 20000, 'x') AS BLOB), 41, 0, X'7B7D', 'SubDL en · no match', '{}', '{"part":31}',
        X'0102', '{"nothing":false,"languages":{"English":true}}', '{"target":"English","revision":[]}', 'failed', 'No answer'),
    (6, 5, X'2F73686F77732F42', 'B', 1, 2, 0, X'02', 0, 'idle', NULL, NULL,
        NULL, NULL, NULL, 1, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
    (8, 5, X'2F73686F77732F43', 'C', 1, 3, 1, X'03', 2, 'blocked', 'Cannot decode', NULL,
        NULL, NULL, 42, 0, X'5B5D', NULL, NULL, NULL, NULL, '{"nothing":true,"languages":{}}', NULL, NULL, NULL),
    (9, 5, X'2F73686F77732F44', 'Removed', NULL, NULL, 0, X'04', 0, 'idle', NULL, NULL,
        NULL, NULL, NULL, 0, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);
DELETE FROM editions WHERE id = 9;
INSERT INTO publications (id, edition_id, generation, target, source, proposal, revision, destination, digest, token, previous, state, local) VALUES
    (1, 4, 6, '"English"', X'00', '"Offset"', '{}', X'2F61', X'00', 'first', NULL, 'backup', 0),
    (2, 4, 7, '"English"', X'00', '"Offset"', '{}', X'2F61', X'01', 'second', 1, 'writing', 0);
INSERT INTO left_as_is VALUES (4, 7, NULL);
INSERT INTO transcripts VALUES (4, X'00', X'5B5D');
CREATE TABLE before AS SELECT * FROM editions;
