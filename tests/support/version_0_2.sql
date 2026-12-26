-- What version 0.2 has written into its databases, with a file and a job that waits.
CREATE TABLE "schema_migrations" ("version" VARCHAR(255) NOT NULL PRIMARY KEY);
CREATE TABLE "active_storage_blobs" (
  "id" %number%,
  "key" VARCHAR(255) NOT NULL,
  "filename" VARCHAR(255) NOT NULL,
  "content_type" VARCHAR(255) NOT NULL,
  "byte_size" BIGINT NOT NULL,
  "checksum" VARCHAR(255) NOT NULL,
  "created_at" VARCHAR(32) NOT NULL
);
CREATE UNIQUE INDEX "index_active_storage_blobs_on_key" ON "active_storage_blobs" ("key");
CREATE TABLE "active_storage_attachments" (
  "id" %number%,
  "name" VARCHAR(255) NOT NULL,
  "record_type" VARCHAR(255) NOT NULL,
  "record_id" BIGINT NOT NULL,
  "blob_id" BIGINT NOT NULL REFERENCES "active_storage_blobs"("id"),
  "created_at" VARCHAR(32) NOT NULL
);
CREATE INDEX "index_active_storage_attachments_on_blob_id" ON "active_storage_attachments" ("blob_id");
CREATE INDEX "index_active_storage_attachments_on_record_type_and_record_id_and_name" ON "active_storage_attachments" ("record_type", "record_id", "name");
CREATE TABLE "noolara_jobs" (
  "id" %number%,
  "job_class" VARCHAR(255) NOT NULL,
  "queue" VARCHAR(255) NOT NULL DEFAULT 'default',
  "arguments" TEXT NOT NULL,
  "attempts" INTEGER NOT NULL DEFAULT 0,
  "last_error" TEXT,
  "run_at" VARCHAR(32) NOT NULL,
  "locked_at" VARCHAR(32),
  "locked_by" VARCHAR(255),
  "finished_at" VARCHAR(32),
  "failed_at" VARCHAR(32),
  "created_at" VARCHAR(32) NOT NULL
);
CREATE INDEX "index_noolara_jobs_on_run_at" ON "noolara_jobs" ("run_at");
CREATE TABLE "cats" (
  "id" %number%,
  "name" VARCHAR(255) NOT NULL
);
INSERT INTO "schema_migrations" VALUES ('00000000000001'), ('00000000000002'), ('20260103000000');
INSERT INTO "cats" ("name") VALUES ('Tom');
INSERT INTO "active_storage_blobs" ("key", "filename", "content_type", "byte_size", "checksum", "created_at") VALUES
  ('68c9baac740462c07fb74b0bc2f4', 'note.txt', 'text/plain', 14, '696cbad380e3dc0c4a6cdb44bcc2c864be63eb619469b8b07aa43e80b5ab7ca1', '2026-12-26T21:18:03.649907Z');
INSERT INTO "active_storage_attachments" ("name", "record_type", "record_id", "blob_id", "created_at") VALUES
  ('photo', 'Cat', 1, 1, '2026-12-26T21:18:03.652633Z');
INSERT INTO "noolara_jobs" ("job_class", "arguments", "run_at", "created_at") VALUES
  ('RenameJob', '{"name":"Rex"}', '2026-12-26T21:18:03.654362Z', '2026-12-26T21:18:03.654382Z');
