CREATE TABLE `migrations`(
  `id` integer primary key autoincrement not null,
  `migration` varchar not null,
  `batch` integer not null
);
CREATE TABLE `users`(
  `id` integer primary key autoincrement not null,
  `name` varchar not null,
  `email` varchar not null,
  `email_verified_at` datetime null,
  `password` varchar not null,
  `remember_token` varchar null,
  `created_at` datetime null,
  `updated_at` datetime null,
  `role` varchar not null default 'user',
  `phone` varchar not null default '+995 555 504 730'
);
CREATE UNIQUE INDEX `users_email_unique` on `users`(`email`);
CREATE TABLE `sessions`(
  `id` varchar not null,
  `user_id` integer null,
  `ip_address` varchar null,
  `user_agent` text null,
  `payload` text not null,
  `last_activity` datetime not null,
  primary key(`id`)
);
CREATE INDEX `sessions_user_id_index` on `sessions`(`user_id`);
CREATE INDEX `sessions_last_activity_index` on `sessions`(`last_activity`);
CREATE TABLE `cache`(
  `key` varchar not null,
  `value` text not null,
  `expiration` datetime not null,
  primary key(`key`)
);
CREATE INDEX `cache_expiration_index` on `cache`(`expiration`);
CREATE TABLE `cache_locks`(
  `key` varchar not null,
  `owner` varchar not null,
  `expiration` datetime not null,
  primary key(`key`)
);
CREATE INDEX `cache_locks_expiration_index` on `cache_locks`(`expiration`);
CREATE TABLE `jobs`(
  `id` integer primary key autoincrement not null,
  `queue` varchar not null,
  `payload` text not null,
  `attempts` integer not null default 0,
  `reserved_at` datetime null,
  `available_at` datetime not null,
  `created_at` datetime not null
);
CREATE INDEX `jobs_queue_id_index` on `jobs`(`queue`, `id`);
CREATE TABLE `failed_jobs`(
  `id` integer primary key autoincrement not null,
  `job_id` varchar not null,
  `connection` varchar not null,
  `queue` varchar not null,
  `payload` text not null,
  `error` text not null,
  `failed_at` datetime not null
);
CREATE UNIQUE INDEX `failed_jobs_job_id_unique` on `failed_jobs`(`job_id`);
CREATE INDEX `failed_jobs_connection_queue_failed_at_index` on `failed_jobs`(
  `connection`,
  `queue`,
  `failed_at`
);
CREATE TABLE `job_batches`(
  `id` varchar not null,
  `name` varchar null,
  `total_jobs` integer not null,
  `pending_jobs` integer not null,
  `failed_jobs` integer not null,
  `options` text not null,
  `created_at` datetime not null,
  `cancelled_at` datetime null,
  `finished_at` datetime null,
  primary key(`id`)
);
CREATE TABLE `job_batch_jobs`(
  `batch_id` varchar not null,
  `job_id` varchar not null,
  `status` varchar not null,
  primary key(`batch_id`, `job_id`)
);
CREATE TABLE `scans`(
  `id` integer primary key autoincrement not null,
  `pipeline_id` integer not null,
  `cv_id` integer not null,
  `score` double not null,
  `decision` varchar not null,
  `archetype` varchar not null,
  `confidence` varchar not null,
  `summary` text not null,
  `evaluation` text not null,
  `model` varchar not null,
  `evaluated_at` datetime not null,
  `created_at` datetime null,
  `updated_at` datetime null,
  constraint `scans_pipeline_id_foreign` foreign key(`pipeline_id`) references `pipelines`(`id`) on delete cascade,
  constraint `scans_cv_id_foreign` foreign key(`cv_id`) references `cvs`(`id`) on delete cascade
);
CREATE UNIQUE INDEX `scans_pipeline_id_unique` on `scans`(`pipeline_id`);
CREATE TABLE `scan_runs`(
  `id` integer primary key autoincrement not null,
  `user_id` integer not null,
  `cv_id` integer not null,
  `status` varchar not null default 'queued',
  `input` text not null,
  `force` tinyint(1) not null default 0,
  `max_jobs` integer not null default 20,
  `evaluated` integer not null default 0,
  `skipped` integer not null default 0,
  `failed` integer not null default 0,
  `duplicates` integer not null default 0,
  `error` text null,
  `started_at` datetime null,
  `finished_at` datetime null,
  `created_at` datetime null,
  `updated_at` datetime null,
  constraint `scan_runs_user_id_foreign` foreign key(`user_id`) references `users`(`id`) on delete cascade,
  constraint `scan_runs_cv_id_foreign` foreign key(`cv_id`) references `cvs`(`id`) on delete cascade
);
CREATE INDEX `scan_runs_status_index` on `scan_runs`(`status`);
CREATE INDEX `scan_runs_user_id_status_index` on `scan_runs`(
  `user_id`,
  `status`
);
CREATE TABLE `assistant_messages`(
  `id` integer primary key autoincrement not null,
  `user_id` integer not null,
  `role` varchar not null,
  `status` varchar not null default 'streaming',
  `content` text not null default '',
  `reasoning` text null,
  `activities` text not null default '[]',
  `results` text not null default '[]',
  `model` varchar null,
  `error` text null,
  `created_at` datetime null,
  `updated_at` datetime null,
  constraint `assistant_messages_user_id_foreign` foreign key(`user_id`) references `users`(`id`) on delete cascade
);
CREATE INDEX `assistant_messages_status_index` on `assistant_messages`(
  `status`
);
CREATE INDEX `assistant_messages_user_id_id_index` on `assistant_messages`(
  `user_id`,
  `id`
);
CREATE TABLE "cvs"(
  `id` integer primary key autoincrement not null,
  `cv_type` varchar not null,
  `full_name` varchar not null,
  `role` varchar not null,
  `location` varchar not null,
  `linkedin_url` varchar not null,
  `github_url` varchar not null,
  `summary` text not null,
  `work_history` text not null,
  `skills` text not null,
  `projects` text not null,
  `education` text not null,
  `certificates` text not null,
  `created_at` datetime null,
  `updated_at` datetime null,
  `status` integer not null default 0,
  `pipeline_id` integer null,
  constraint `cvs_pipeline_id_foreign` foreign key(`pipeline_id`) references `pipelines`(`id`) on delete cascade
);
CREATE UNIQUE INDEX `cvs_pipeline_id_unique` on `cvs`(`pipeline_id`);
CREATE TABLE `cover_letters`(
  `id` integer primary key autoincrement not null,
  `pipeline_id` integer not null,
  `cv_id` integer not null,
  `full_name` varchar not null,
  `role` varchar not null,
  `location` varchar not null,
  `linkedin_url` varchar not null,
  `github_url` varchar not null,
  `content` text not null,
  `created_at` datetime null,
  `updated_at` datetime null,
  constraint `cover_letters_pipeline_id_foreign` foreign key(`pipeline_id`) references `pipelines`(`id`) on delete cascade,
  constraint `cover_letters_cv_id_foreign` foreign key(`cv_id`) references `cvs`(`id`) on delete cascade
);
CREATE UNIQUE INDEX `cover_letters_pipeline_id_unique` on `cover_letters`(
  `pipeline_id`
);
CREATE TABLE `workflow_runs`(
  `id` varchar not null,
  `workflow` varchar not null,
  `input` text not null,
  `context` text not null,
  `connection` varchar not null,
  `queue` varchar not null,
  `status` varchar not null,
  `output` text null,
  `error` text null,
  `wake_at` datetime null,
  `leased_until` datetime null,
  `lease_token` varchar null,
  `created_at` datetime not null,
  `finished_at` datetime null,
  `unique_key` varchar null,
  `purge_data` tinyint(1) not null default 0,
  primary key(`id`)
);
CREATE UNIQUE INDEX `workflow_runs_unique_key_unique` on `workflow_runs`(
  `unique_key`
);
CREATE INDEX `workflow_runs_workflow_id_index` on `workflow_runs`(
  `workflow`,
  `id`
);
CREATE INDEX `workflow_runs_status_wake_at_index` on `workflow_runs`(
  `status`,
  `wake_at`
);
CREATE INDEX `workflow_runs_finished_at_index` on `workflow_runs`(
  `finished_at`
);
CREATE TABLE `workflow_steps`(
  `id` integer primary key autoincrement not null,
  `run_id` varchar not null,
  `kind` varchar not null,
  `name` varchar not null,
  `status` varchar not null,
  `tries` integer not null,
  `output` text null,
  `error` text null,
  `wake_at` datetime null,
  `started_at` datetime not null,
  `finished_at` datetime null
);
CREATE UNIQUE INDEX `workflow_steps_run_id_kind_name_unique` on `workflow_steps`(
  `run_id`,
  `kind`,
  `name`
);
CREATE TABLE `workflow_waits`(
  `token` varchar not null,
  `run_id` varchar not null,
  `number` integer null,
  `resumed_at` datetime null,
  primary key(`token`)
);
CREATE INDEX `workflow_waits_run_id_index` on `workflow_waits`(`run_id`);
CREATE TABLE `workflow_resumes`(
  `run_id` varchar not null,
  `token` varchar not null,
  `number` integer not null,
  `value` text not null,
  `created_at` datetime not null,
  primary key(`run_id`, `token`, `number`)
);
CREATE TABLE `workflow_attributes`(
  `run_id` varchar not null,
  `name` varchar not null,
  `value` varchar not null,
  primary key(`run_id`, `name`)
);
CREATE INDEX `workflow_attributes_name_value_index` on `workflow_attributes`(
  `name`,
  `value`
);
CREATE TABLE `apply_runs`(
  `id` integer primary key autoincrement not null,
  `user_id` integer not null,
  `pipeline_id` integer not null,
  `workflow_run_id` varchar null,
  `status` varchar not null default 'queued',
  `phase` integer not null default 1,
  `current_url` text null,
  `target_id` varchar null,
  `application_started` tinyint(1) not null default 0,
  `message` text null,
  `error` text null,
  `steps` text not null,
  `finished_at` datetime null,
  `created_at` datetime null,
  `updated_at` datetime null,
  constraint `apply_runs_user_id_foreign` foreign key(`user_id`) references `users`(`id`) on delete cascade,
  constraint `apply_runs_pipeline_id_foreign` foreign key(`pipeline_id`) references `pipelines`(`id`) on delete cascade
);
CREATE INDEX `apply_runs_status_index` on `apply_runs`(`status`);
CREATE INDEX `apply_runs_user_id_status_index` on `apply_runs`(
  `user_id`,
  `status`
);
CREATE INDEX `apply_runs_pipeline_id_id_index` on `apply_runs`(
  `pipeline_id`,
  `id`
);
CREATE INDEX `apply_runs_workflow_run_id_index` on `apply_runs`(
  `workflow_run_id`
);
CREATE TABLE `scan_sources`(
  `id` integer primary key autoincrement not null,
  `user_id` integer not null,
  `url` text not null,
  `enabled` tinyint(1) not null default 1,
  `kind` varchar null,
  `needs_browser` tinyint(1) not null default 0,
  `mapping` text null,
  `body_hash` varchar null,
  `favicon_path` text null,
  `favicon_type` varchar null,
  `favicon_attempted_at` datetime null,
  `last_fetched_at` datetime null,
  `last_error` text null,
  `created_at` datetime null,
  `updated_at` datetime null,
  constraint `scan_sources_user_id_foreign` foreign key(`user_id`) references `users`(`id`) on delete cascade
);
CREATE UNIQUE INDEX `scan_sources_user_id_url_unique` on `scan_sources`(
  `user_id`,
  `url`
);
CREATE TABLE "pipelines"(
  `id` integer primary key autoincrement not null,
  `url` text not null,
  `original_url` text not null,
  `source_url` text null,
  `status` varchar not null,
  `payload` text null,
  `error` text null,
  `fetched_at` datetime null,
  `created_at` datetime null,
  `updated_at` datetime null,
  `applied_at` datetime null,
  `source_id` integer null,
  `evaluated_at` datetime null,
  `evaluation_started_at` datetime null,
  constraint `pipelines_source_id_foreign` foreign key(`source_id`) references `scan_sources`(`id`) on delete cascade
);
CREATE INDEX `pipelines_status_index` on `pipelines`(`status`);
CREATE UNIQUE INDEX `pipelines_url_unique` on `pipelines`(`url`);
CREATE INDEX `pipelines_source_id_index` on `pipelines`(`source_id`);
CREATE TABLE `scan_source_settings`(
  `id` integer primary key autoincrement not null,
  `scan_source_id` integer not null,
  `start_folded` tinyint(1) not null default 0,
  `created_at` datetime null,
  `updated_at` datetime null,
  `tags` text not null default '[]',
  `pinned_at` datetime null,
  constraint `scan_source_settings_scan_source_id_foreign` foreign key(`scan_source_id`) references `scan_sources`(`id`) on delete cascade
);
CREATE UNIQUE INDEX `scan_source_settings_scan_source_id_unique` on `scan_source_settings`(
  `scan_source_id`
);

INSERT INTO migrations VALUES(1,'0001_01_01_000000_create_users_table',1);
INSERT INTO migrations VALUES(2,'0001_01_01_000001_create_cache_table',1);
INSERT INTO migrations VALUES(3,'0001_01_01_000002_create_jobs_table',1);
INSERT INTO migrations VALUES(4,'2026_12_03_000000_create_cvs_table',1);
INSERT INTO migrations VALUES(5,'2026_12_05_000000_add_role_to_users_table',1);
INSERT INTO migrations VALUES(6,'2026_12_05_000001_create_pipelines_table',1);
INSERT INTO migrations VALUES(7,'2026_12_05_000002_create_scans_table',1);
INSERT INTO migrations VALUES(8,'2026_12_06_000000_create_scan_runs_table',1);
INSERT INTO migrations VALUES(9,'2026_12_06_000001_create_assistant_messages_table',1);
INSERT INTO migrations VALUES(10,'2026_12_06_000002_add_status_and_pipeline_to_cvs_table',1);
INSERT INTO migrations VALUES(11,'2026_12_07_000000_create_cover_letters_table',1);
INSERT INTO migrations VALUES(12,'2026_12_07_000001_create_workflow_tables',1);
INSERT INTO migrations VALUES(13,'2026_12_07_000002_create_apply_runs_table',1);
INSERT INTO migrations VALUES(14,'2026_12_09_000000_add_phone_to_users_table',1);
INSERT INTO migrations VALUES(15,'2026_12_10_000000_add_applied_at_to_pipelines_table',1);
INSERT INTO migrations VALUES(16,'2026_12_11_000000_create_scan_sources_table',1);
INSERT INTO migrations VALUES(17,'2026_12_11_000001_add_source_and_evaluation_fields_to_pipelines_table',1);
INSERT INTO migrations VALUES(18,'2026_12_11_000002_create_scan_source_settings_table',1);
INSERT INTO migrations VALUES(19,'2026_12_11_000003_add_tags_to_scan_source_settings_table',1);
INSERT INTO migrations VALUES(20,'2026_12_11_000004_add_pinned_at_to_scan_source_settings_table',1);
