CREATE TABLE public.apply_runs (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    pipeline_id bigint NOT NULL,
    workflow_run_id uuid,
    status character varying(255) DEFAULT 'queued'::character varying NOT NULL,
    phase integer DEFAULT 1 NOT NULL,
    current_url text,
    target_id character varying(255),
    application_started boolean DEFAULT false NOT NULL,
    message text,
    error text,
    steps json NOT NULL,
    finished_at timestamp(6) without time zone,
    created_at timestamp(6) without time zone,
    updated_at timestamp(6) without time zone
);

CREATE SEQUENCE public.apply_runs_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.apply_runs_id_seq OWNED BY public.apply_runs.id;

CREATE TABLE public.assistant_messages (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    role character varying(255) NOT NULL,
    status character varying(255) DEFAULT 'streaming'::character varying NOT NULL,
    content text DEFAULT ''::text NOT NULL,
    reasoning text,
    activities json DEFAULT '[]'::json NOT NULL,
    results json DEFAULT '[]'::json NOT NULL,
    model character varying(255),
    error text,
    created_at timestamp(6) without time zone,
    updated_at timestamp(6) without time zone
);

CREATE SEQUENCE public.assistant_messages_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.assistant_messages_id_seq OWNED BY public.assistant_messages.id;

CREATE TABLE public.cache (
    key character varying(255) NOT NULL,
    value text NOT NULL,
    expiration timestamp(6) without time zone NOT NULL
);

CREATE TABLE public.cache_locks (
    key character varying(255) NOT NULL,
    owner character varying(255) NOT NULL,
    expiration timestamp(6) without time zone NOT NULL
);

CREATE TABLE public.cover_letters (
    id bigint NOT NULL,
    pipeline_id bigint NOT NULL,
    cv_id bigint NOT NULL,
    full_name character varying(255) NOT NULL,
    role character varying(255) NOT NULL,
    location character varying(255) NOT NULL,
    linkedin_url character varying(255) NOT NULL,
    github_url character varying(255) NOT NULL,
    content json NOT NULL,
    created_at timestamp(6) without time zone,
    updated_at timestamp(6) without time zone
);

CREATE SEQUENCE public.cover_letters_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.cover_letters_id_seq OWNED BY public.cover_letters.id;

CREATE TABLE public.cvs (
    id bigint NOT NULL,
    cv_type character varying(255) NOT NULL,
    full_name character varying(255) NOT NULL,
    role character varying(255) NOT NULL,
    location character varying(255) NOT NULL,
    linkedin_url character varying(255) NOT NULL,
    github_url character varying(255) NOT NULL,
    summary text NOT NULL,
    work_history json NOT NULL,
    skills json NOT NULL,
    projects json NOT NULL,
    education json NOT NULL,
    certificates json NOT NULL,
    created_at timestamp(6) without time zone,
    updated_at timestamp(6) without time zone,
    status smallint DEFAULT 0 NOT NULL,
    pipeline_id bigint
);

CREATE SEQUENCE public.cvs_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.cvs_id_seq OWNED BY public.cvs.id;

CREATE TABLE public.failed_jobs (
    id bigint NOT NULL,
    job_id character varying(36) NOT NULL,
    connection character varying(255) NOT NULL,
    queue character varying(255) NOT NULL,
    payload text NOT NULL,
    error text NOT NULL,
    failed_at timestamp(6) without time zone NOT NULL
);

CREATE SEQUENCE public.failed_jobs_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.failed_jobs_id_seq OWNED BY public.failed_jobs.id;

CREATE TABLE public.job_batch_jobs (
    batch_id character varying(36) NOT NULL,
    job_id character varying(36) NOT NULL,
    status character varying(16) NOT NULL
);

CREATE TABLE public.job_batches (
    id character varying(36) NOT NULL,
    name character varying(255),
    total_jobs integer NOT NULL,
    pending_jobs integer NOT NULL,
    failed_jobs integer NOT NULL,
    options text NOT NULL,
    created_at timestamp(6) without time zone NOT NULL,
    cancelled_at timestamp(6) without time zone,
    finished_at timestamp(6) without time zone
);

CREATE TABLE public.jobs (
    id bigint NOT NULL,
    queue character varying(255) NOT NULL,
    payload text NOT NULL,
    attempts integer DEFAULT 0 NOT NULL,
    reserved_at timestamp(6) without time zone,
    available_at timestamp(6) without time zone NOT NULL,
    created_at timestamp(6) without time zone NOT NULL
);

CREATE SEQUENCE public.jobs_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.jobs_id_seq OWNED BY public.jobs.id;

CREATE TABLE public.migrations (
    id integer NOT NULL,
    migration character varying(255) NOT NULL,
    batch integer NOT NULL
);

CREATE SEQUENCE public.migrations_id_seq
    AS integer
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.migrations_id_seq OWNED BY public.migrations.id;

CREATE TABLE public.pipelines (
    id bigint NOT NULL,
    url text NOT NULL,
    original_url text NOT NULL,
    source_url text,
    status character varying(255) NOT NULL,
    payload json,
    error text,
    fetched_at timestamp(6) without time zone,
    created_at timestamp(6) without time zone,
    updated_at timestamp(6) without time zone,
    applied_at timestamp(6) without time zone,
    source_id bigint,
    evaluated_at timestamp(6) without time zone,
    evaluation_started_at timestamp(6) without time zone
);

CREATE SEQUENCE public.pipelines_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.pipelines_id_seq OWNED BY public.pipelines.id;

CREATE TABLE public.scan_runs (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    cv_id bigint NOT NULL,
    status character varying(255) DEFAULT 'queued'::character varying NOT NULL,
    input json NOT NULL,
    force boolean DEFAULT false NOT NULL,
    max_jobs integer DEFAULT 20 NOT NULL,
    evaluated integer DEFAULT 0 NOT NULL,
    skipped integer DEFAULT 0 NOT NULL,
    failed integer DEFAULT 0 NOT NULL,
    duplicates integer DEFAULT 0 NOT NULL,
    error text,
    started_at timestamp(6) without time zone,
    finished_at timestamp(6) without time zone,
    created_at timestamp(6) without time zone,
    updated_at timestamp(6) without time zone
);

CREATE SEQUENCE public.scan_runs_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.scan_runs_id_seq OWNED BY public.scan_runs.id;

CREATE TABLE public.scan_source_settings (
    id bigint NOT NULL,
    scan_source_id bigint NOT NULL,
    start_folded boolean DEFAULT false NOT NULL,
    created_at timestamp(6) without time zone,
    updated_at timestamp(6) without time zone,
    tags json DEFAULT '[]'::json NOT NULL,
    pinned_at timestamp(6) without time zone
);

CREATE SEQUENCE public.scan_source_settings_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.scan_source_settings_id_seq OWNED BY public.scan_source_settings.id;

CREATE TABLE public.scan_sources (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    url text NOT NULL,
    enabled boolean DEFAULT true NOT NULL,
    kind character varying(255),
    needs_browser boolean DEFAULT false NOT NULL,
    mapping json,
    body_hash character varying(255),
    favicon_path text,
    favicon_type character varying(255),
    favicon_attempted_at timestamp(6) without time zone,
    last_fetched_at timestamp(6) without time zone,
    last_error text,
    created_at timestamp(6) without time zone,
    updated_at timestamp(6) without time zone
);

CREATE SEQUENCE public.scan_sources_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.scan_sources_id_seq OWNED BY public.scan_sources.id;

CREATE TABLE public.scans (
    id bigint NOT NULL,
    pipeline_id bigint NOT NULL,
    cv_id bigint NOT NULL,
    score double precision NOT NULL,
    decision character varying(255) NOT NULL,
    archetype character varying(255) NOT NULL,
    confidence character varying(255) NOT NULL,
    summary text NOT NULL,
    evaluation json NOT NULL,
    model character varying(255) NOT NULL,
    evaluated_at timestamp(6) without time zone NOT NULL,
    created_at timestamp(6) without time zone,
    updated_at timestamp(6) without time zone
);

CREATE SEQUENCE public.scans_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.scans_id_seq OWNED BY public.scans.id;

CREATE TABLE public.sessions (
    id character varying(255) NOT NULL,
    user_id bigint,
    ip_address character varying(45),
    user_agent text,
    payload text NOT NULL,
    last_activity timestamp(6) without time zone NOT NULL
);

CREATE TABLE public.users (
    id bigint NOT NULL,
    name character varying(255) NOT NULL,
    email character varying(255) NOT NULL,
    email_verified_at timestamp(6) without time zone,
    password character varying(255) NOT NULL,
    remember_token character varying(100),
    created_at timestamp(6) without time zone,
    updated_at timestamp(6) without time zone,
    role character varying(32) DEFAULT 'user'::character varying NOT NULL,
    phone character varying(255) DEFAULT '+995 555 504 730'::character varying NOT NULL
);

CREATE SEQUENCE public.users_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.users_id_seq OWNED BY public.users.id;

CREATE TABLE public.workflow_attributes (
    run_id character varying(36) NOT NULL,
    name character varying(255) NOT NULL,
    value character varying(255) NOT NULL
);

CREATE TABLE public.workflow_resumes (
    run_id character varying(36) NOT NULL,
    token character varying(255) NOT NULL,
    number bigint NOT NULL,
    value text NOT NULL,
    created_at timestamp(6) without time zone NOT NULL
);

CREATE TABLE public.workflow_runs (
    id character varying(36) NOT NULL,
    workflow character varying(255) NOT NULL,
    input text NOT NULL,
    context text NOT NULL,
    connection character varying(255) NOT NULL,
    queue character varying(255) NOT NULL,
    status character varying(16) NOT NULL,
    output text,
    error text,
    wake_at timestamp(6) without time zone,
    leased_until timestamp(6) without time zone,
    lease_token character varying(36),
    created_at timestamp(6) without time zone NOT NULL,
    finished_at timestamp(6) without time zone,
    unique_key character varying(255),
    purge_data boolean DEFAULT false NOT NULL
);

CREATE TABLE public.workflow_steps (
    id bigint NOT NULL,
    run_id character varying(36) NOT NULL,
    kind character varying(8) NOT NULL,
    name character varying(255) NOT NULL,
    status character varying(16) NOT NULL,
    tries integer NOT NULL,
    output text,
    error text,
    wake_at timestamp(6) without time zone,
    started_at timestamp(6) without time zone NOT NULL,
    finished_at timestamp(6) without time zone
);

CREATE SEQUENCE public.workflow_steps_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE public.workflow_steps_id_seq OWNED BY public.workflow_steps.id;

CREATE TABLE public.workflow_waits (
    token character varying(255) NOT NULL,
    run_id character varying(36) NOT NULL,
    number integer,
    resumed_at timestamp(6) without time zone
);

ALTER TABLE ONLY public.apply_runs ALTER COLUMN id SET DEFAULT nextval('public.apply_runs_id_seq'::regclass);

ALTER TABLE ONLY public.assistant_messages ALTER COLUMN id SET DEFAULT nextval('public.assistant_messages_id_seq'::regclass);

ALTER TABLE ONLY public.cover_letters ALTER COLUMN id SET DEFAULT nextval('public.cover_letters_id_seq'::regclass);

ALTER TABLE ONLY public.cvs ALTER COLUMN id SET DEFAULT nextval('public.cvs_id_seq'::regclass);

ALTER TABLE ONLY public.failed_jobs ALTER COLUMN id SET DEFAULT nextval('public.failed_jobs_id_seq'::regclass);

ALTER TABLE ONLY public.jobs ALTER COLUMN id SET DEFAULT nextval('public.jobs_id_seq'::regclass);

ALTER TABLE ONLY public.migrations ALTER COLUMN id SET DEFAULT nextval('public.migrations_id_seq'::regclass);

ALTER TABLE ONLY public.pipelines ALTER COLUMN id SET DEFAULT nextval('public.pipelines_id_seq'::regclass);

ALTER TABLE ONLY public.scan_runs ALTER COLUMN id SET DEFAULT nextval('public.scan_runs_id_seq'::regclass);

ALTER TABLE ONLY public.scan_source_settings ALTER COLUMN id SET DEFAULT nextval('public.scan_source_settings_id_seq'::regclass);

ALTER TABLE ONLY public.scan_sources ALTER COLUMN id SET DEFAULT nextval('public.scan_sources_id_seq'::regclass);

ALTER TABLE ONLY public.scans ALTER COLUMN id SET DEFAULT nextval('public.scans_id_seq'::regclass);

ALTER TABLE ONLY public.users ALTER COLUMN id SET DEFAULT nextval('public.users_id_seq'::regclass);

ALTER TABLE ONLY public.workflow_steps ALTER COLUMN id SET DEFAULT nextval('public.workflow_steps_id_seq'::regclass);

ALTER TABLE ONLY public.apply_runs
    ADD CONSTRAINT apply_runs_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.assistant_messages
    ADD CONSTRAINT assistant_messages_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.cache_locks
    ADD CONSTRAINT cache_locks_pkey PRIMARY KEY (key);

ALTER TABLE ONLY public.cache
    ADD CONSTRAINT cache_pkey PRIMARY KEY (key);

ALTER TABLE ONLY public.cover_letters
    ADD CONSTRAINT cover_letters_pipeline_id_unique UNIQUE (pipeline_id);

ALTER TABLE ONLY public.cover_letters
    ADD CONSTRAINT cover_letters_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.cvs
    ADD CONSTRAINT cvs_pipeline_id_unique UNIQUE (pipeline_id);

ALTER TABLE ONLY public.cvs
    ADD CONSTRAINT cvs_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.failed_jobs
    ADD CONSTRAINT failed_jobs_job_id_unique UNIQUE (job_id);

ALTER TABLE ONLY public.failed_jobs
    ADD CONSTRAINT failed_jobs_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.job_batch_jobs
    ADD CONSTRAINT job_batch_jobs_pkey PRIMARY KEY (batch_id, job_id);

ALTER TABLE ONLY public.job_batches
    ADD CONSTRAINT job_batches_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.jobs
    ADD CONSTRAINT jobs_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.migrations
    ADD CONSTRAINT migrations_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.pipelines
    ADD CONSTRAINT pipelines_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.pipelines
    ADD CONSTRAINT pipelines_url_unique UNIQUE (url);

ALTER TABLE ONLY public.scan_runs
    ADD CONSTRAINT scan_runs_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.scan_source_settings
    ADD CONSTRAINT scan_source_settings_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.scan_source_settings
    ADD CONSTRAINT scan_source_settings_scan_source_id_unique UNIQUE (scan_source_id);

ALTER TABLE ONLY public.scan_sources
    ADD CONSTRAINT scan_sources_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.scan_sources
    ADD CONSTRAINT scan_sources_user_id_url_unique UNIQUE (user_id, url);

ALTER TABLE ONLY public.scans
    ADD CONSTRAINT scans_pipeline_id_unique UNIQUE (pipeline_id);

ALTER TABLE ONLY public.scans
    ADD CONSTRAINT scans_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.sessions
    ADD CONSTRAINT sessions_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.users
    ADD CONSTRAINT users_email_unique UNIQUE (email);

ALTER TABLE ONLY public.users
    ADD CONSTRAINT users_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.workflow_attributes
    ADD CONSTRAINT workflow_attributes_pkey PRIMARY KEY (run_id, name);

ALTER TABLE ONLY public.workflow_resumes
    ADD CONSTRAINT workflow_resumes_pkey PRIMARY KEY (run_id, token, number);

ALTER TABLE ONLY public.workflow_runs
    ADD CONSTRAINT workflow_runs_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.workflow_runs
    ADD CONSTRAINT workflow_runs_unique_key_unique UNIQUE (unique_key);

ALTER TABLE ONLY public.workflow_steps
    ADD CONSTRAINT workflow_steps_pkey PRIMARY KEY (id);

ALTER TABLE ONLY public.workflow_steps
    ADD CONSTRAINT workflow_steps_run_id_kind_name_unique UNIQUE (run_id, kind, name);

ALTER TABLE ONLY public.workflow_waits
    ADD CONSTRAINT workflow_waits_pkey PRIMARY KEY (token);

CREATE INDEX apply_runs_pipeline_id_id_index ON public.apply_runs USING btree (pipeline_id, id);

CREATE INDEX apply_runs_status_index ON public.apply_runs USING btree (status);

CREATE INDEX apply_runs_user_id_status_index ON public.apply_runs USING btree (user_id, status);

CREATE INDEX apply_runs_workflow_run_id_index ON public.apply_runs USING btree (workflow_run_id);

CREATE INDEX assistant_messages_status_index ON public.assistant_messages USING btree (status);

CREATE INDEX assistant_messages_user_id_id_index ON public.assistant_messages USING btree (user_id, id);

CREATE INDEX cache_expiration_index ON public.cache USING btree (expiration);

CREATE INDEX cache_locks_expiration_index ON public.cache_locks USING btree (expiration);

CREATE INDEX failed_jobs_connection_queue_failed_at_index ON public.failed_jobs USING btree (connection, queue, failed_at);

CREATE INDEX jobs_queue_id_index ON public.jobs USING btree (queue, id);

CREATE INDEX pipelines_source_id_index ON public.pipelines USING btree (source_id);

CREATE INDEX pipelines_status_index ON public.pipelines USING btree (status);

CREATE INDEX scan_runs_status_index ON public.scan_runs USING btree (status);

CREATE INDEX scan_runs_user_id_status_index ON public.scan_runs USING btree (user_id, status);

CREATE INDEX sessions_last_activity_index ON public.sessions USING btree (last_activity);

CREATE INDEX sessions_user_id_index ON public.sessions USING btree (user_id);

CREATE INDEX workflow_attributes_name_value_index ON public.workflow_attributes USING btree (name, value);

CREATE INDEX workflow_runs_finished_at_index ON public.workflow_runs USING btree (finished_at);

CREATE INDEX workflow_runs_status_wake_at_index ON public.workflow_runs USING btree (status, wake_at);

CREATE INDEX workflow_runs_workflow_id_index ON public.workflow_runs USING btree (workflow, id);

CREATE INDEX workflow_waits_run_id_index ON public.workflow_waits USING btree (run_id);

ALTER TABLE ONLY public.apply_runs
    ADD CONSTRAINT apply_runs_pipeline_id_foreign FOREIGN KEY (pipeline_id) REFERENCES public.pipelines(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.apply_runs
    ADD CONSTRAINT apply_runs_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.assistant_messages
    ADD CONSTRAINT assistant_messages_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.cover_letters
    ADD CONSTRAINT cover_letters_cv_id_foreign FOREIGN KEY (cv_id) REFERENCES public.cvs(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.cover_letters
    ADD CONSTRAINT cover_letters_pipeline_id_foreign FOREIGN KEY (pipeline_id) REFERENCES public.pipelines(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.cvs
    ADD CONSTRAINT cvs_pipeline_id_foreign FOREIGN KEY (pipeline_id) REFERENCES public.pipelines(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.pipelines
    ADD CONSTRAINT pipelines_source_id_foreign FOREIGN KEY (source_id) REFERENCES public.scan_sources(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.scan_runs
    ADD CONSTRAINT scan_runs_cv_id_foreign FOREIGN KEY (cv_id) REFERENCES public.cvs(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.scan_runs
    ADD CONSTRAINT scan_runs_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.scan_source_settings
    ADD CONSTRAINT scan_source_settings_scan_source_id_foreign FOREIGN KEY (scan_source_id) REFERENCES public.scan_sources(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.scan_sources
    ADD CONSTRAINT scan_sources_user_id_foreign FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.scans
    ADD CONSTRAINT scans_cv_id_foreign FOREIGN KEY (cv_id) REFERENCES public.cvs(id) ON DELETE CASCADE;

ALTER TABLE ONLY public.scans
    ADD CONSTRAINT scans_pipeline_id_foreign FOREIGN KEY (pipeline_id) REFERENCES public.pipelines(id) ON DELETE CASCADE;

COPY public.migrations (id, migration, batch) FROM stdin;
1	0001_01_01_000000_create_users_table	1
2	0001_01_01_000001_create_cache_table	1
3	0001_01_01_000002_create_jobs_table	1
4	2026_12_03_000000_create_cvs_table	1
5	2026_12_05_000000_add_role_to_users_table	1
6	2026_12_05_000001_create_pipelines_table	1
7	2026_12_05_000002_create_scans_table	1
8	2026_12_06_000000_create_scan_runs_table	1
9	2026_12_06_000001_create_assistant_messages_table	1
10	2026_12_06_000002_add_status_and_pipeline_to_cvs_table	1
11	2026_12_07_000000_create_cover_letters_table	1
12	2026_12_07_000001_create_workflow_tables	1
13	2026_12_07_000002_create_apply_runs_table	1
14	2026_12_09_000000_add_phone_to_users_table	1
15	2026_12_10_000000_add_applied_at_to_pipelines_table	1
16	2026_12_11_000000_create_scan_sources_table	1
17	2026_12_11_000001_add_source_and_evaluation_fields_to_pipelines_table	1
18	2026_12_11_000002_create_scan_source_settings_table	1
19	2026_12_11_000003_add_tags_to_scan_source_settings_table	1
20	2026_12_11_000004_add_pinned_at_to_scan_source_settings_table	1
\.

SELECT pg_catalog.setval('public.migrations_id_seq', 20, true);
