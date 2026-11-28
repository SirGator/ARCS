//! SQLite-Implementierung des unveränderlichen Artefakt-Stores.

mod act_fences;
mod classification;
mod current_updates;
mod graph;
mod metadata;
mod retrieval;
mod scoped_pages;
pub use metadata::{ArtifactMetadata, MetadataField, MetadataValue};
mod text_index;
pub use scoped_pages::ScopedArtifactRow;
pub use text_index::TextIndexTrace;

use rusqlite::{Connection, OptionalExtension, params};

use crate::core::security::Classification;
use crate::core::{
    Artifact, SchemaId, SchemaRegistry, SequenceIdGenerator, SubjectId, ValidationError, VersionId,
    validate_artifact,
};
use crate::store::RelationKind;

/// Fehler an der Validierungs- oder Persistenzgrenze.
#[derive(Debug)]
pub enum StoreError {
    /// SQLite konnte eine Operation nicht durchführen.
    Database(rusqlite::Error),
    /// Ein Artefakt konnte nicht verlustfrei serialisiert werden.
    Serialization(serde_json::Error),
    /// Das Artefakt hat seine kontrollierte Prüfung nicht bestanden.
    Validation(ValidationError),
    /// Die neue Version setzt die Historie nicht lückenlos fort.
    VersionConflict {
        expected: u64,
        actual: u64,
    },
    /// Das Kantengewicht liegt außerhalb des geschlossenen Bereichs `-1.0..=1.0`.
    InvalidEdgeWeight(f64),
    /// Nur ein Artifact mit Subject kann einen Current-State-Zeiger bilden.
    MissingSubject,
    /// Eine bereits persistierte Schema-ID darf nie einen anderen Vertrag erhalten.
    SchemaDrift(SchemaId),
    IdempotencyConflict,
    InvalidIdNamespace,
    InvalidPageLimits,
    InvalidEventBatch,
    InvalidCurrentBatch,
    OpenActFences,
    ProjectionTooLarge,
    /// Eine deklarierte Schutzstufe liegt unter der geerbten Stufe.
    ///
    /// Eine Herabstufung braucht eine belegte Freigabe. Ohne sie wird der
    /// Commit abgelehnt, damit kein Inhalt unterhalb seiner Herkunft
    /// weiterwandert.
    UnauthorizedDowngrade {
        /// Vom Erzeuger deklarierte Stufe.
        declared: Classification,
        /// Aus den Quellen geerbte Stufe.
        inherited: Classification,
    },
    /// Der Herkunftsbeleg einer Herabstufung ist unvollständig.
    IncompleteDeclassification,
}

/// Core-seitiger Wiederholungsschlüssel und kanonische ursprüngliche Eingabe.
pub(crate) struct Idempotency<'a> {
    pub key: &'a str,
    pub input: &'a str,
}

/// Ein Eintrag des global geordneten, unveränderlichen Artifact-Logs.
#[derive(Debug, Clone, PartialEq)]
pub struct CommittedArtifact {
    pub sequence: u64,
    pub artifact: Artifact,
}

// Diese Konvertierungen halten `?` lesbar und bewahren die Fehlerursache.
impl From<rusqlite::Error> for StoreError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Database(value)
    }
}

impl From<serde_json::Error> for StoreError {
    fn from(value: serde_json::Error) -> Self {
        Self::Serialization(value)
    }
}

/// Append-only SQLite-Speicher für versionierte Artefakte.
///
/// Eine gespeicherte Version wird nie aktualisiert. Neue Erkenntnisse werden
/// als neue Version oder separates, referenzierendes Artefakt angehängt.
pub struct SqliteArtifactStore {
    connection: Connection,
}

impl SqliteArtifactStore {
    /// Öffnet oder erzeugt einen persistenten Store am angegebenen Pfad.
    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Self, StoreError> {
        Self::from_connection(Connection::open(path)?)
    }

    /// Erzeugt einen flüchtigen Store für Tests und Demos.
    pub fn in_memory() -> Result<Self, StoreError> {
        Self::from_connection(Connection::open_in_memory()?)
    }

    /// Initialisiert das idempotent anlegbare Datenbankschema.
    fn from_connection(connection: Connection) -> Result<Self, StoreError> {
        // `version_id` ist global eindeutig. Der zweite UNIQUE-Constraint
        // verhindert konkurrierende Versionen derselben Nummer. `sequence`
        // bewahrt die tatsächliche Commit-Reihenfolge.
        connection.execute_batch(
            "
            PRAGMA foreign_keys = ON;
            PRAGMA busy_timeout = 5000;
            CREATE TABLE IF NOT EXISTS artifact_versions (
                sequence       INTEGER PRIMARY KEY AUTOINCREMENT,
                version_id     TEXT NOT NULL UNIQUE,
                artifact_id    TEXT NOT NULL,
                version        INTEGER NOT NULL CHECK (version >= 1),
                stream_key     TEXT NOT NULL,
                schema_id      TEXT NOT NULL,
                subject        TEXT,
                artifact_json  TEXT NOT NULL,
                committed_at   TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                UNIQUE (artifact_id, version)
            );
            CREATE INDEX IF NOT EXISTS idx_artifact_versions_stream
                ON artifact_versions(stream_key, sequence);
            CREATE TABLE IF NOT EXISTS artifact_edges (
                sequence         INTEGER PRIMARY KEY AUTOINCREMENT,
                from_version_id  TEXT NOT NULL,
                to_version_id    TEXT NOT NULL,
                weight           REAL NOT NULL CHECK (
                    weight >= -1.0 AND weight <= 1.0
                ),
                connected_at     TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                UNIQUE (from_version_id, to_version_id),
                FOREIGN KEY (from_version_id)
                    REFERENCES artifact_versions(version_id),
                FOREIGN KEY (to_version_id)
                    REFERENCES artifact_versions(version_id)
            );
            CREATE INDEX IF NOT EXISTS idx_artifact_edges_from
                ON artifact_edges(from_version_id, sequence);
            CREATE TABLE IF NOT EXISTS artifact_relations (
                sequence         INTEGER PRIMARY KEY AUTOINCREMENT,
                from_version_id  TEXT NOT NULL,
                to_version_id    TEXT NOT NULL,
                relation_kind    TEXT NOT NULL,
                related_at       TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                UNIQUE (from_version_id, to_version_id, relation_kind),
                FOREIGN KEY (from_version_id)
                    REFERENCES artifact_versions(version_id),
                FOREIGN KEY (to_version_id)
                    REFERENCES artifact_versions(version_id)
            );
            CREATE INDEX IF NOT EXISTS idx_artifact_relations_from
                ON artifact_relations(from_version_id, sequence);
            CREATE INDEX IF NOT EXISTS idx_artifact_relations_from_kind
                ON artifact_relations(from_version_id, relation_kind, sequence);
            CREATE INDEX IF NOT EXISTS idx_artifact_relations_to_kind
                ON artifact_relations(to_version_id, relation_kind, sequence);
            CREATE INDEX IF NOT EXISTS idx_artifact_versions_schema_sequence
                ON artifact_versions(schema_id, sequence);
            CREATE TABLE IF NOT EXISTS current_artifacts (
                subject       TEXT NOT NULL,
                schema_id     TEXT NOT NULL,
                version_id    TEXT NOT NULL UNIQUE,
                updated_at    TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                PRIMARY KEY (subject, schema_id),
                FOREIGN KEY (version_id)
                    REFERENCES artifact_versions(version_id)
            );
            CREATE TABLE IF NOT EXISTS schema_bindings (
                schema_id    TEXT PRIMARY KEY,
                schema_json  TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS id_generator_epochs (
                epoch INTEGER PRIMARY KEY AUTOINCREMENT,
                node TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS store_identity (
                singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
                authority TEXT NOT NULL
            );
            INSERT OR IGNORE INTO store_identity VALUES (1, lower(hex(randomblob(16))));
            CREATE TABLE IF NOT EXISTS reservation_act_controllers (
                reservation_version TEXT NOT NULL REFERENCES artifact_versions(version_id),
                adapter_id TEXT NOT NULL,
                capability_id TEXT NOT NULL,
                closed_at TEXT,
                PRIMARY KEY (reservation_version, adapter_id, capability_id)
            );
            CREATE TABLE IF NOT EXISTS reservation_controller_migration (
                singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
                legacy_through_sequence INTEGER NOT NULL
            );
            INSERT OR IGNORE INTO reservation_controller_migration
                SELECT 1, COALESCE(MAX(sequence), 0) FROM artifact_versions;
            CREATE TABLE IF NOT EXISTS ingress_receipts (
                receipt_key TEXT PRIMARY KEY,
                input_json TEXT NOT NULL,
                version_id TEXT NOT NULL REFERENCES artifact_versions(version_id)
            );
            ",
        )?;
        ensure_subject_history_schema(&connection)?;
        connection.execute("CREATE INDEX IF NOT EXISTS idx_artifact_versions_schema_subject_sequence ON artifact_versions(schema_id,subject,sequence)",[])?;
        Ok(Self { connection })
    }

    pub(crate) fn authority_id(&self) -> Result<String, StoreError> {
        Ok(self.connection.query_row(
            "SELECT authority FROM store_identity WHERE singleton=1",
            [],
            |row| row.get(0),
        )?)
    }

    /// Reserviert vor der ersten ID einen dauerhaften, exklusiven Namensraum.
    /// Mehrere Hosts und Neustarts an derselben Datenbank erhalten getrennte
    /// Epochen. Die IDs sind nur innerhalb dieser Datenbank garantiert eindeutig.
    pub fn durable_id_generator(&self, node: &str) -> Result<SequenceIdGenerator, StoreError> {
        if node.is_empty()
            || node.len() > 64
            || !node
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err(StoreError::InvalidIdNamespace);
        }
        let transaction = self.connection.unchecked_transaction()?;
        transaction.execute("INSERT INTO id_generator_epochs (node) VALUES (?1)", [node])?;
        let epoch = transaction.last_insert_rowid();
        transaction.commit()?;
        Ok(SequenceIdGenerator::new(format!("store-{epoch}-{node}")))
    }

    /// Speichert Observation/Action und Wiederholungsbeleg in einem Commit.
    /// Ein Replay liefert die ursprüngliche Logposition, ohne Current-State
    /// auf eine ältere Observation zurückzusetzen.
    pub(crate) fn append_current_related_once(
        &self,
        artifact: &Artifact,
        registry: &SchemaRegistry,
        receipt: Idempotency<'_>,
        relations: &[(VersionId, RelationKind)],
    ) -> Result<CommittedArtifact, StoreError> {
        validate_artifact(artifact, registry).map_err(StoreError::Validation)?;
        let subject = artifact
            .subject
            .as_ref()
            .ok_or(StoreError::MissingSubject)?;
        // Serialize receipt inspection with its append. A deferred reader
        // upgraded after another reader has committed can fail immediately
        // with SQLITE_BUSY instead of waiting for the configured timeout.
        let transaction = rusqlite::Transaction::new_unchecked(
            &self.connection,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let existing: Option<(String, i64, String)> = transaction
            .query_row(
                "SELECT receipts.input_json, versions.sequence, versions.artifact_json
             FROM ingress_receipts AS receipts JOIN artifact_versions AS versions
             ON versions.version_id = receipts.version_id WHERE receipts.receipt_key = ?1",
                [receipt.key],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        if let Some((input, sequence, json)) = existing {
            if input != receipt.input {
                return Err(StoreError::IdempotencyConflict);
            }
            return Ok(CommittedArtifact {
                sequence: sequence as u64,
                artifact: serde_json::from_str(&json)?,
            });
        }
        let (sequence, resolved) = append_validated(&transaction, artifact)?;
        transaction.execute(
            "INSERT INTO current_artifacts (subject, schema_id, version_id)
             VALUES (?1, ?2, ?3) ON CONFLICT(subject, schema_id) DO UPDATE SET
             version_id = excluded.version_id, updated_at = CURRENT_TIMESTAMP",
            params![subject.0, artifact.schema_id.0, artifact.version_id.0],
        )?;
        insert_relations(&transaction, &artifact.version_id, relations)?;
        transaction.execute(
            "INSERT INTO ingress_receipts (receipt_key, input_json, version_id) VALUES (?1, ?2, ?3)",
            params![receipt.key, receipt.input, artifact.version_id.0],
        )?;
        transaction.commit()?;
        Ok(CommittedArtifact {
            sequence,
            artifact: resolved,
        })
    }

    /// Historischer Input und Empfangsbeleg ohne Änderung des Current-State.
    pub(crate) fn append_event_once(
        &self,
        artifact: &Artifact,
        registry: &SchemaRegistry,
        receipt: Idempotency<'_>,
    ) -> Result<Artifact, StoreError> {
        validate_artifact(artifact, registry).map_err(StoreError::Validation)?;
        let transaction = self.connection.unchecked_transaction()?;
        let previous: Option<(String,String)> = transaction.query_row(
            "SELECT r.input_json,v.artifact_json FROM ingress_receipts r JOIN artifact_versions v ON v.version_id=r.version_id WHERE r.receipt_key=?1",
            [receipt.key], |row| Ok((row.get(0)?,row.get(1)?)),
        ).optional()?;
        if let Some((input, json)) = previous {
            if input != receipt.input {
                return Err(StoreError::IdempotencyConflict);
            }
            return Ok(serde_json::from_str(&json)?);
        }
        // Die Auflösung läuft vor dem Idempotenzvergleich: Gespeichert ist
        // immer die wirksame Stufe, nicht die Deklaration des Erzeugers.
        let resolved = classification::resolve(&transaction, artifact)?;
        let existing: Option<String> = transaction
            .query_row(
                "SELECT artifact_json FROM artifact_versions WHERE version_id=?1",
                [&artifact.version_id.0],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(json) = existing {
            if serde_json::from_str::<Artifact>(&json)? != resolved {
                return Err(StoreError::IdempotencyConflict);
            }
        } else {
            append_resolved(&transaction, &resolved)?;
        }
        transaction.execute(
            "INSERT INTO ingress_receipts VALUES (?1,?2,?3)",
            params![receipt.key, receipt.input, artifact.version_id.0],
        )?;
        transaction.commit()?;
        Ok(resolved)
    }

    /// Validiert und speichert genau eine unveränderliche Artefaktversion.
    ///
    /// Rückgabe ist die gespeicherte Fassung mit der aufgelösten Schutzstufe.
    pub(crate) fn append(
        &self,
        artifact: &Artifact,
        registry: &SchemaRegistry,
    ) -> Result<Artifact, StoreError> {
        // Kein Artefakt darf die Schema-Sicherheitsgrenze umgehen.
        validate_artifact(artifact, registry).map_err(StoreError::Validation)?;
        let (_, resolved) = append_validated(&self.connection, artifact)?;
        Ok(resolved)
    }

    /// Bindet alle bekannten Schema-IDs atomar an ihre kanonischen Dokumente.
    ///
    /// Eine schon persistierte ID darf nur mit demselben Dokument erneut
    /// gebunden werden. Schema-Evolution benötigt deshalb immer eine neue ID.
    pub(crate) fn bind_schemas(&self, registry: &SchemaRegistry) -> Result<(), StoreError> {
        let transaction = self.connection.unchecked_transaction()?;
        for schema in registry.definitions() {
            let canonical = serde_json::to_string(&schema.document)?;
            let existing: Option<String> = transaction
                .query_row(
                    "SELECT schema_json FROM schema_bindings WHERE schema_id = ?1",
                    params![schema.id.0],
                    |row| row.get(0),
                )
                .optional()?;
            match existing {
                Some(existing) if existing != canonical => {
                    return Err(StoreError::SchemaDrift(schema.id.clone()));
                }
                Some(_) => {}
                None => {
                    transaction.execute(
                        "INSERT INTO schema_bindings (schema_id, schema_json) VALUES (?1, ?2)",
                        params![schema.id.0, canonical],
                    )?;
                }
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// Hängt eine historische Version an und setzt im selben Commit den
    /// aktuellen Zustand ihres `(subject, schema_id)`-Slots.
    pub(crate) fn append_current(
        &self,
        artifact: &Artifact,
        registry: &SchemaRegistry,
    ) -> Result<u64, StoreError> {
        self.append_current_related(artifact, registry, &[])
    }

    /// Hängt eine Version an und setzt im selben Commit den aktuellen Zustand.
    ///
    /// Rückgabe ist die gespeicherte Fassung mit der aufgelösten Schutzstufe.
    /// Arbeitskontexte brauchen beide Wirkungen in einem Commit: Ein Kontext,
    /// der sichtbar ist, aber nicht als aktueller Stand gilt, würde beim
    /// Wiederanlauf einen fremden Zustand fortschreiben.
    pub(crate) fn append_current_resolved(
        &self,
        artifact: &Artifact,
        registry: &SchemaRegistry,
    ) -> Result<Artifact, StoreError> {
        validate_artifact(artifact, registry).map_err(StoreError::Validation)?;
        let subject = artifact
            .subject
            .as_ref()
            .ok_or(StoreError::MissingSubject)?;

        let transaction = self.connection.unchecked_transaction()?;
        let (_, resolved) = append_validated(&transaction, artifact)?;
        transaction.execute(
            "INSERT INTO current_artifacts (subject, schema_id, version_id)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(subject, schema_id) DO UPDATE SET
                 version_id = excluded.version_id,
                 updated_at = CURRENT_TIMESTAMP",
            params![subject.0, artifact.schema_id.0, artifact.version_id.0],
        )?;
        transaction.commit()?;
        Ok(resolved)
    }

    /// Atomare Current-State-Aufnahme mit ausgehenden semantischen Relationen.
    pub(crate) fn append_current_related(
        &self,
        artifact: &Artifact,
        registry: &SchemaRegistry,
        relations: &[(VersionId, RelationKind)],
    ) -> Result<u64, StoreError> {
        self.append_current_related_inner(artifact, registry, relations)
            .map(|(sequence, _)| sequence)
    }

    /// Atomare Current-State-Aufnahme mit Relationen und aufgelöster Schutzstufe.
    ///
    /// Formale Nachweise brauchen beide Wirkungen in einem Commit: Ein
    /// sichtbarer Bericht, der zugleich der aktuelle Stand ist, und die
    /// semantische Beziehung zum geprüften Nachweis.
    pub(crate) fn append_current_related_resolved(
        &self,
        artifact: &Artifact,
        registry: &SchemaRegistry,
        relations: &[(VersionId, RelationKind)],
    ) -> Result<Artifact, StoreError> {
        self.append_current_related_inner(artifact, registry, relations)
            .map(|(_, resolved)| resolved)
    }

    fn append_current_related_inner(
        &self,
        artifact: &Artifact,
        registry: &SchemaRegistry,
        relations: &[(VersionId, RelationKind)],
    ) -> Result<(u64, Artifact), StoreError> {
        validate_artifact(artifact, registry).map_err(StoreError::Validation)?;
        let subject = artifact
            .subject
            .as_ref()
            .ok_or(StoreError::MissingSubject)?;

        let transaction = self.connection.unchecked_transaction()?;
        let (sequence, resolved) = append_validated(&transaction, artifact)?;
        transaction.execute(
            "INSERT INTO current_artifacts (subject, schema_id, version_id)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(subject, schema_id) DO UPDATE SET
                 version_id = excluded.version_id,
                 updated_at = CURRENT_TIMESTAMP",
            params![subject.0, artifact.schema_id.0, artifact.version_id.0],
        )?;
        insert_relations(&transaction, &artifact.version_id, relations)?;
        transaction.commit()?;
        Ok((sequence, resolved))
    }

    /// Speichert einen neuen Current-State zusammen mit einem unveränderlichen
    /// Ereignis im selben Commit. Invocation-Status und fachliches Resultat
    /// können dadurch nach einem Neustart nicht auseinanderlaufen.
    pub(crate) fn append_current_with_event(
        &self,
        current: &Artifact,
        event: &Artifact,
        registry: &SchemaRegistry,
        event_relations: &[(VersionId, RelationKind)],
    ) -> Result<(), StoreError> {
        self.append_current_with_events(current, &[(event, event_relations)], registry, &[])
    }

    /// A bounded set of related events and one current-state transition share
    /// the same commit, including links between the new events themselves.
    pub(crate) fn append_current_with_events(
        &self,
        current: &Artifact,
        events: &[(&Artifact, &[(VersionId, RelationKind)])],
        registry: &SchemaRegistry,
        current_relations: &[(VersionId, RelationKind)],
    ) -> Result<(), StoreError> {
        if !(1..=8).contains(&events.len()) {
            return Err(StoreError::InvalidEventBatch);
        }
        validate_artifact(current, registry).map_err(StoreError::Validation)?;
        for (event, _) in events {
            validate_artifact(event, registry).map_err(StoreError::Validation)?;
        }
        let subject = current.subject.as_ref().ok_or(StoreError::MissingSubject)?;

        let transaction = self.connection.unchecked_transaction()?;
        for (event, _) in events {
            append_validated(&transaction, event)?;
        }
        append_validated(&transaction, current)?;
        transaction.execute(
            "INSERT INTO current_artifacts (subject, schema_id, version_id)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(subject, schema_id) DO UPDATE SET
                 version_id = excluded.version_id,
                 updated_at = CURRENT_TIMESTAMP",
            params![subject.0, current.schema_id.0, current.version_id.0],
        )?;
        for (event, relations) in events {
            insert_relations(&transaction, &event.version_id, relations)?;
        }
        insert_relations(&transaction, &current.version_id, current_relations)?;
        transaction.commit()?;
        Ok(())
    }

    /// Speichert zwei Current-State-Updates atomar. Dies wird für Resultate
    /// benötigt, die selbst ihren fachlichen Current-State fortschreiben.
    pub(crate) fn append_two_current_related(
        &self,
        first: &Artifact,
        first_relations: &[(VersionId, RelationKind)],
        second: &Artifact,
        registry: &SchemaRegistry,
    ) -> Result<(), StoreError> {
        validate_artifact(first, registry).map_err(StoreError::Validation)?;
        validate_artifact(second, registry).map_err(StoreError::Validation)?;
        let first_subject = first.subject.as_ref().ok_or(StoreError::MissingSubject)?;
        let second_subject = second.subject.as_ref().ok_or(StoreError::MissingSubject)?;

        let transaction = self.connection.unchecked_transaction()?;
        append_validated(&transaction, first)?;
        append_validated(&transaction, second)?;
        for (artifact, subject) in [(first, first_subject), (second, second_subject)] {
            transaction.execute(
                "INSERT INTO current_artifacts (subject, schema_id, version_id)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(subject, schema_id) DO UPDATE SET
                     version_id = excluded.version_id,
                     updated_at = CURRENT_TIMESTAMP",
                params![subject.0, artifact.schema_id.0, artifact.version_id.0],
            )?;
        }
        insert_relations(&transaction, &first.version_id, first_relations)?;
        transaction.commit()?;
        Ok(())
    }

    /// Atomare Event-Aufnahme mit ausgehenden semantischen Relationen.
    pub(crate) fn append_related(
        &self,
        artifact: &Artifact,
        registry: &SchemaRegistry,
        relations: &[(VersionId, RelationKind)],
    ) -> Result<(), StoreError> {
        validate_artifact(artifact, registry).map_err(StoreError::Validation)?;
        let transaction = self.connection.unchecked_transaction()?;
        append_validated(&transaction, artifact)?;
        insert_relations(&transaction, &artifact.version_id, relations)?;
        transaction.commit()?;
        Ok(())
    }

    /// Liest eine exakte Version anhand ihrer globalen Versions-ID.
    pub fn get(&self, version_id: &VersionId) -> Result<Option<Artifact>, StoreError> {
        let json: Option<String> = self
            .connection
            .query_row(
                "SELECT artifact_json FROM artifact_versions WHERE version_id = ?1",
                params![version_id.0],
                |row| row.get(0),
            )
            .optional()?;
        json.map(|json| serde_json::from_str(&json).map_err(StoreError::Serialization))
            .transpose()
    }

    /// Commit cursor of an exact artifact version, including after reopening.
    pub fn committed_sequence(&self, version: &VersionId) -> Result<Option<u64>, StoreError> {
        self.connection
            .query_row(
                "SELECT sequence FROM artifact_versions WHERE version_id = ?1",
                [&version.0],
                |row| row.get::<_, i64>(0).map(|sequence| sequence as u64),
            )
            .optional()
            .map_err(StoreError::from)
    }

    /// Letzter vorhandener Commit-Cursor, ohne das historische Log zu laden.
    pub fn latest_sequence(&self) -> Result<u64, StoreError> {
        self.connection
            .query_row(
                "SELECT COALESCE(MAX(sequence),0) FROM artifact_versions",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map(|sequence| sequence as u64)
            .map_err(StoreError::from)
    }

    /// Liest das globale Artifact-Log nach einem exklusiven Commit-Cursor.
    ///
    /// Die Reihenfolge entspricht exakt der SQLite-Commit-Sequenz. Darauf
    /// können abgeleitete Read-Models nach einem Neustart deterministisch
    /// aufgebaut werden, ohne ihre eigene Historie zu persistieren.
    pub fn committed_after(&self, sequence: u64) -> Result<Vec<CommittedArtifact>, StoreError> {
        self.committed_page_after(sequence, usize::MAX)
    }

    /// Begrenzte Seite des Logs für dauerhaft laufende Consumer.
    pub fn committed_page_after(
        &self,
        sequence: u64,
        limit: usize,
    ) -> Result<Vec<CommittedArtifact>, StoreError> {
        let sequence = sequence.min(i64::MAX as u64) as i64;
        let limit = limit.min(i64::MAX as usize) as i64;
        let mut statement = self.connection.prepare(
            "SELECT sequence, artifact_json
             FROM artifact_versions
             WHERE sequence > ?1
             ORDER BY sequence LIMIT ?2",
        )?;
        let rows = statement.query_map(params![sequence, limit], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?;

        rows.map(|row| {
            let (sequence, json) = row?;
            Ok(CommittedArtifact {
                sequence: sequence as u64,
                artifact: serde_json::from_str(&json)?,
            })
        })
        .collect()
    }

    /// Liest die höchste bekannte Version einer Artefaktidentität.
    pub fn latest(&self, artifact_id: &str) -> Result<Option<Artifact>, StoreError> {
        let json: Option<String> = self
            .connection
            .query_row(
                "SELECT artifact_json FROM artifact_versions
                 WHERE artifact_id = ?1 ORDER BY version DESC LIMIT 1",
                params![artifact_id],
                |row| row.get(0),
            )
            .optional()?;
        json.map(|json| serde_json::from_str(&json).map_err(StoreError::Serialization))
            .transpose()
    }

    /// Liest das zuerst gespeicherte Artefakt eines stabilen Streams.
    pub fn find_by_stream_key(&self, stream_key: &str) -> Result<Option<Artifact>, StoreError> {
        let json: Option<String> = self
            .connection
            .query_row(
                "SELECT artifact_json FROM artifact_versions
                 WHERE stream_key = ?1 ORDER BY sequence LIMIT 1",
                params![stream_key],
                |row| row.get(0),
            )
            .optional()?;
        json.map(|json| serde_json::from_str(&json).map_err(StoreError::Serialization))
            .transpose()
    }

    /// Liest ausschließlich die aktuellste Sicht auf ein fachliches Subject.
    ///
    /// Historische Versionen bleiben weiterhin über `get` erreichbar.
    pub fn current(
        &self,
        subject: &SubjectId,
        schema_id: &SchemaId,
    ) -> Result<Option<Artifact>, StoreError> {
        let json: Option<String> = self
            .connection
            .query_row(
                "SELECT versions.artifact_json
                 FROM current_artifacts AS current
                 JOIN artifact_versions AS versions
                   ON versions.version_id = current.version_id
                 WHERE current.subject = ?1 AND current.schema_id = ?2",
                params![subject.0, schema_id.0],
                |row| row.get(0),
            )
            .optional()?;
        json.map(|json| serde_json::from_str(&json).map_err(StoreError::Serialization))
            .transpose()
    }

    /// Liest die aktuellste Sicht auf alle Artefakte eines Vertrags.
    ///
    /// Der Vertrag wird als Ganzes gelesen: Für jeden fachlichen Subject
    /// zählt nur die neueste Version. Das ist die Grundlage für Sichten, die
    /// über mehrere Subjects hinweg zustandsorientiert arbeiten, ohne die
    /// Historie zu durchsuchen.
    pub fn current_by_schema(&self, schema_id: &SchemaId) -> Result<Vec<Artifact>, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT versions.artifact_json
             FROM current_artifacts AS current
             JOIN artifact_versions AS versions
               ON versions.version_id = current.version_id
             WHERE current.schema_id = ?1
             ORDER BY current.subject",
        )?;
        let rows = statement.query_map(params![schema_id.0], |row| row.get(0))?;
        rows.map(|row| {
            let json: String = row?;
            serde_json::from_str(&json).map_err(StoreError::Serialization)
        })
        .collect()
    }

    /// Liest alle gespeicherten Sichtstände eines `(subject, schema_id)`-Slots.
    ///
    /// Die Reihenfolge entspricht der unveränderlichen Commit-Reihenfolge und
    /// bleibt deshalb auch nach einem Neustart deterministisch replaybar.
    pub fn history(
        &self,
        subject: &SubjectId,
        schema_id: &SchemaId,
    ) -> Result<Vec<Artifact>, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT artifact_json
             FROM artifact_versions
             WHERE subject = ?1 AND schema_id = ?2
             ORDER BY sequence",
        )?;
        let rows = statement.query_map(params![subject.0, schema_id.0], |row| {
            row.get::<_, String>(0)
        })?;

        rows.map(|row| {
            let json = row?;
            serde_json::from_str(&json).map_err(StoreError::Serialization)
        })
        .collect()
    }

    /// Gibt die Anzahl aller gespeicherten Artefaktversionen zurück.
    pub fn len(&self) -> Result<u64, StoreError> {
        let count: i64 =
            self.connection
                .query_row("SELECT COUNT(*) FROM artifact_versions", [], |row| {
                    row.get(0)
                })?;
        Ok(count as u64)
    }

    /// Prüft ohne Mutation, ob der Store noch leer ist.
    pub fn is_empty(&self) -> Result<bool, StoreError> {
        Ok(self.len()? == 0)
    }
}

/// Führt den gemeinsamen append-only Teil auf einer Connection oder
/// Transaction aus. Validierung erfolgt immer vor dem Aufruf.
fn append_validated(
    connection: &Connection,
    artifact: &Artifact,
) -> Result<(u64, Artifact), StoreError> {
    // Die wirksame Schutzstufe wird vor dem Schreiben aufgelöst. Damit kann
    // kein Artefakt unterhalb der Stufe seiner Herkunft gespeichert werden.
    let resolved = classification::resolve(connection, artifact)?;
    let sequence = append_resolved(connection, &resolved)?;
    Ok((sequence, resolved))
}

/// Führt den gemeinsamen append-only Teil auf einer Connection oder
/// Transaction aus. Validierung und Auflösung erfolgen immer vor dem Aufruf.
fn append_resolved(connection: &Connection, artifact: &Artifact) -> Result<u64, StoreError> {
    // Die erste Version muss 1 sein; danach ist nur der direkte Nachfolger
    // erlaubt. So entstehen keine nicht replaybaren Lücken.
    let latest: Option<i64> = connection
        .query_row(
            "SELECT MAX(version) FROM artifact_versions WHERE artifact_id = ?1",
            params![artifact.artifact_id.0],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    let expected = latest.map_or(1, |version| version as u64 + 1);
    if artifact.version != expected {
        return Err(StoreError::VersionConflict {
            expected,
            actual: artifact.version,
        });
    }

    let json = serde_json::to_string(artifact)?;
    connection.execute(
        "INSERT INTO artifact_versions
         (version_id, artifact_id, version, stream_key, schema_id, subject, artifact_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            artifact.version_id.0,
            artifact.artifact_id.0,
            artifact.version as i64,
            artifact.stream_key,
            artifact.schema_id.0,
            artifact.subject.as_ref().map(|subject| &subject.0),
            json
        ],
    )?;
    Ok(connection.last_insert_rowid() as u64)
}

/// Ergänzt ältere Datenbanken um die indexierbare Subject-Spalte.
///
/// Frühe ARCS-Stores hielten das Subject nur im JSON-Umschlag. Beim ersten
/// Öffnen wird es einmalig übernommen; danach pflegt jeder Append die Spalte
/// direkt. Dadurch bleiben bestehende Historien vollständig abfragbar.
fn ensure_subject_history_schema(connection: &Connection) -> Result<(), StoreError> {
    let has_subject: bool = connection.query_row(
        "SELECT EXISTS (
             SELECT 1
             FROM pragma_table_info('artifact_versions')
             WHERE name = 'subject'
         )",
        [],
        |row| row.get(0),
    )?;

    if has_subject {
        connection.execute(
            "CREATE INDEX IF NOT EXISTS idx_artifact_versions_subject_schema
             ON artifact_versions(subject, schema_id, sequence)
             WHERE subject IS NOT NULL",
            [],
        )?;
        return Ok(());
    }

    // SQLite führt auch Schemaänderungen transaktional aus. Ein Abbruch kann
    // daher keine halb migrierte Datenbank mit leerer Subject-Spalte lassen.
    let transaction = connection.unchecked_transaction()?;
    transaction.execute("ALTER TABLE artifact_versions ADD COLUMN subject TEXT", [])?;

    let legacy_rows = {
        let mut statement =
            transaction.prepare("SELECT version_id, artifact_json FROM artifact_versions")?;
        statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?
    };

    for (version_id, json) in legacy_rows {
        let artifact: Artifact = serde_json::from_str(&json)?;
        if let Some(subject) = artifact.subject {
            transaction.execute(
                "UPDATE artifact_versions SET subject = ?1 WHERE version_id = ?2",
                params![subject.0, version_id],
            )?;
        }
    }

    transaction.execute(
        "CREATE INDEX IF NOT EXISTS idx_artifact_versions_subject_schema
         ON artifact_versions(subject, schema_id, sequence)
         WHERE subject IS NOT NULL",
        [],
    )?;
    transaction.commit()?;
    Ok(())
}

fn insert_relations(
    connection: &Connection,
    from: &VersionId,
    relations: &[(VersionId, RelationKind)],
) -> Result<(), StoreError> {
    for (to, kind) in relations {
        connection.execute(
            "INSERT INTO artifact_relations
             (from_version_id, to_version_id, relation_kind)
             VALUES (?1, ?2, ?3)",
            params![from.0, to.0, kind.as_str()],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod classification_tests;
#[cfg(test)]
mod tests;
