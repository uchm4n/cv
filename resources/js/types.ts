export type UserRole = 'admin' | 'user';

export interface User {
    id: number;
    name: string;
    email: string;
    role: UserRole;
}

export type SharedData = {
    name: string;
    status: string | null;
    auth: { user: User | null };
    local_password: boolean;
    local_standalone: boolean;
    serverMode: boolean;
    remoteBrowserUrl: string | null;
    serverOriginUrl: string | null;
    realtime_audience?: string;
    knowledge_vault: boolean;
};

export type CvType = 'full_stack_developer' | 'ai_developer' | 'custom';

export type ScanView = 'day' | 'week' | 'month';

export type PipelineStatus = 'fetched' | 'evaluated' | 'skipped' | 'failed';

export type Decision = 'apply' | 'consider' | 'research_first' | 'skip';

export type Confidence = 'low' | 'medium' | 'high';

export interface PipelineCard {
    pipeline_id: number;
    url: string;
    original_url: string;
    source_url: string | null;
    host: string;
    status: PipelineStatus;
    company: string | null;
    title: string | null;
    location: string | null;
    salary: string | null;
    apply_url: string | null;
    score: number | null;
    decision: Decision | null;
    confidence: Confidence | null;
    summary: string | null;
    created_at: string;
    applied_at: string | null;
    fetched_at: string | null;
    evaluated_at: string | null;
    display_at: string;
}

export type SourceKind = 'json' | 'xml' | 'html';

export interface SourceGroupSettings {
    start_folded: boolean;
    tags: string[];
    pinned_at: string | null;
    scan_interval_seconds: number;
}

export interface ScanSourceCard {
    id: number;
    url: string;
    name: string | null;
    enabled: boolean;
    kind: SourceKind | null;
    needs_browser: boolean;
    has_mapping: boolean;
    mapping: SourceMapping | null;
    last_fetched_at: string | null;
    last_error: string | null;
    fetched_count: number;
    evaluated_count: number;
    fresh_count: number;
    settings: SourceGroupSettings;
}

export interface ScheduledItemCard {
    id: number;
    url: string;
    title: string | null;
    company: string | null;
    location: string | null;
    description: string | null;
    salary: string | null;
    score: number | null;
    metadata: Record<string, string[]>;
    metadata_truncated: boolean;
    posted_at: string | null;
    status: PipelineStatus;
    error: string | null;
    evaluated_at: string | null;
    evaluation_started_at: string | null;
    fetched_at: string | null;
    matched_tags: string[];
}

export interface ItemsPage {
    data: ScheduledItemCard[];
    total: number;
    page: number;
    per_page: number;
    last_page: number;
    evaluation_timeout_seconds: number;
}

export interface FieldMapping {
    select: string;
    attr: string | null;
    many: boolean;
    index?: number;
    children?: boolean;
    display?: 'comma' | 'space' | 'pipe' | 'badges';
}

export type MappingFieldName =
    | 'title'
    | 'url'
    | 'company'
    | 'location'
    | 'description'
    | 'employment_type'
    | 'salary'
    | 'posted_at'
    | 'apply_url';

export interface SourceMapping {
    kind: SourceKind;
    list: string;
    fields: Partial<Record<MappingFieldName, FieldMapping>>;
    metadata: Record<string, FieldMapping>;
    version: number;
}

export interface PickerSession {
    id: string;
    kind: SourceKind;
    final_url: string;
    used_browser: boolean;
}

export interface PickerPreviewItem {
    title: string | null;
    url: string | null;
    description: string | null;
    salary: string | null;
    company: string | null;
    location: string | null;
    posted_at: string | null;
    employment_type: string | null;
    apply_url: string | null;
    metadata: Record<string, string[]>;
}

export interface PickerPreview {
    count: number;
    items: PickerPreviewItem[];
}

export interface DispatchCounts {
    dispatched: number;
    already_evaluating: number;
    already_evaluated: number;
    failed: number;
}

export interface ScanMapData {
    view: ScanView;
    date: string;
    date_provided: boolean;
    from: string;
    to: string;
    entries: PipelineCard[];
}

export type WorkType = 'remote' | 'onsite' | 'hybrid' | 'unspecified';

export interface WorkExperience {
    company: string;
    company_url: string;
    position: string;
    tagline: string;
    location: string;
    work_type: WorkType;
    start_date: string;
    end_date: string | null;
    bullets: string[];
}

export interface SkillGroup {
    title: string;
    items: string[];
}

export interface Project {
    name: string;
    url: string;
    description: string;
}

export interface Education {
    institution: string;
    location: string;
    start_date: string;
    end_date: string;
    description: string;
}

export interface Certificate {
    name: string;
    url: string;
}

export interface Cv {
    id: number;
    cv_type: CvType;
    profile_name: string;
    base_cv_id: number | null;
    full_name: string;
    role: string;
    location: string;
    linkedin_url: string;
    github_url: string;
    summary: string;
    work_history: WorkExperience[];
    skills: SkillGroup[];
    projects: Project[];
    education: Education[];
    certificates: Certificate[];
    status: number;
    pipeline_id: number | null;
    created_at: string;
    updated_at: string;
}

export type CvForm = Omit<Cv, 'id' | 'cv_type' | 'base_cv_id' | 'status' | 'pipeline_id' | 'created_at' | 'updated_at'>;

export interface CvThemeOption {
    key: string;
    name: string;
    description: string;
    tokens: Record<string, string>;
}

export type CvEditorProps =
    | {
          mode: 'create';
          draft: CvForm | null;
          cv: null;
          label: null;
          preview_url: null;
          pdf_url: null;
          theme: string;
          themes: CvThemeOption[];
          wizard_step: string | null;
          wizard_attempt: string | null;
          from_wizard: boolean;
          onboarding_step: string | null;
      }
    | {
          mode: 'edit';
          draft: null;
          cv: Cv;
          label: string;
          preview_url: string;
          pdf_url: string;
          theme: string;
          themes: CvThemeOption[];
          onboarding_step: string | null;
      };

export interface CvSummary {
    id: number;
    profile_name: string;
    label: string;
    full_name: string;
    role: string;
    active: boolean;
    pipeline_id: number | null;
    updated_at: string;
    work_entries: number;
    skills: number;
    projects: number;
}

export interface DashboardStats {
    cv_profiles: number;
    work_entries: number;
    projects: number;
    tracked_sites: number;
    applied_jobs: number;
    applied_in_range: string[];
    average_score: number;
    scans_this_week: number;
}

export type ScanRunStatus = 'queued' | 'running' | 'completed' | 'failed';

export interface ScanCounts {
    evaluated: number;
    skipped: number;
    failed: number;
    duplicates: number;
}

export interface ScanRunCard {
    scan_run_id: number;
    cv_id: number;
    status: ScanRunStatus;
    input: string[];
    force: boolean;
    max_jobs: number;
    counts: ScanCounts;
    error: string | null;
    created_at: string;
    started_at: string | null;
    finished_at: string | null;
}

export type ScanRunFrame = {
    type: 'started' | 'progress' | 'completed' | 'failed';
    run: ScanRunCard;
};

export interface CvOption {
    id: number;
    label: string;
}

export type AssistantRole = 'user' | 'assistant';

export type AssistantStatus = 'streaming' | 'complete' | 'failed';

export interface AssistantActivity {
    tool: string;
    input: unknown;
    output: unknown;
    error: string | null;
}

export type AssistantResult =
    | { kind: 'pipelines'; items: PipelineCard[] }
    | { kind: 'pipeline'; item: PipelineCard }
    | { kind: 'scan_run'; run: ScanRunCard }
    | { kind: 'tailored_cv'; cv_id: number; label: string; active: boolean }
    | { kind: 'error'; message: string };

export interface AssistantMessageView {
    id: number;
    role: AssistantRole;
    status: AssistantStatus;
    content: string;
    reasoning: string | null;
    activities: AssistantActivity[];
    results: AssistantResult[];
    error: string | null;
    created_at: string;
}

export interface AssistantHistoryPage {
    messages: AssistantMessageView[];
    has_more: boolean;
}

export type AssistantFrame =
    | { type: 'reasoning_delta'; message_id: number; delta: string }
    | { type: 'text_delta'; message_id: number; delta: string }
    | { type: 'tool_start'; message_id: number; tool: string; input: unknown }
    | { type: 'tool_end'; message_id: number; tool: string; output: unknown; error: string | null }
    | { type: 'result'; message_id: number; result: AssistantResult }
    | { type: 'done'; message_id: number }
    | { type: 'failed'; message_id: number; error: string };

export interface JobPayload {
    title: string | null;
    company: string | null;
    location: string | null;
    description: string | null;
    description_html?: string;
    employment_type: string | null;
    salary: string | null;
    posted_at: string | null;
    apply_url: string | null;
    page_type: string;
    raw_text: string;
}

export interface EvaluationDimension {
    name: string;
    score: number | null;
    reason: string;
    evidence: 'supported' | 'partial' | 'unknown';
}

export interface RequirementMatch {
    requirement: string;
    importance: 'critical' | 'high' | 'meaningful' | 'preferred' | 'low_signal';
    match: 'strong' | 'partial' | 'missing' | 'na';
    evidence: string;
}

export interface Evaluation {
    score: number;
    decision: Decision;
    archetype: string;
    confidence: Confidence;
    summary: string;
    dimensions: EvaluationDimension[];
    strengths: string[];
    gaps: string[];
    red_flags: string[];
    requirements: RequirementMatch[];
    next_action: string;
}

export interface ScanDetail {
    id: number;
    pipeline_id: number;
    cv_id: number;
    score: number;
    decision: Decision;
    archetype: string;
    confidence: Confidence;
    summary: string;
    evaluation: Evaluation;
    model: string;
    evaluated_at: string;
}

export interface PipelineDetail {
    id: number;
    source_id: number | null;
    url: string;
    original_url: string;
    source_url: string | null;
    status: PipelineStatus;
    payload: JobPayload | null;
    error: string | null;
    applied_at: string | null;
    fetched_at: string | null;
    evaluated_at: string | null;
    evaluation_started_at: string | null;
    created_at: string;
    updated_at: string;
    scan: ScanDetail | null;
    tailored_cv_id: number | null;
    cover_letter_id: number | null;
    document_conflict: boolean;
    apply_run: ApplyRunCard | null;
    apply_run_tab: ApplyTabState | null;
    matched_tags: string[];
    metadata: Record<string, string[]>;
    metadata_fields: SourceMapping['metadata'] | null;
    evaluation_timeout_seconds: number;
}

export type ApplyRunStatus = 'queued' | 'running' | 'needs_human' | 'ready' | 'failed' | 'cancelled';

export type ApplyTabState = 'live' | 'missing' | 'ambiguous' | 'unavailable';

export interface ApplyRunStep {
    step: string;
    at: number;
    url: string | null;
}

export interface ApplyRunCard {
    apply_run_id: number;
    pipeline_id: number;
    status: ApplyRunStatus;
    message: string | null;
    error: string | null;
    current_url: string | null;
    steps: ApplyRunStep[];
    created_at: string;
    finished_at: string | null;
}

export type ApplyRunFrame =
    | { type: 'started'; run: ApplyRunCard }
    | { type: 'progress'; run: ApplyRunCard }
    | { type: 'finished'; run: ApplyRunCard };

export type KnowledgeScope = 'demand' | 'all';

export type SuggestionDecision = 'accept' | 'merge' | 'dismiss';

export type KnowledgeReviewDecision = 'required' | 'alternative' | 'preferred' | 'responsibility' | 'excluded';

export interface TopicCounts {
    postings: number;
    companies: number;
    required: number;
    alternative: number;
    preferred: number;
    responsibility: number;
}

export interface TopicSummary {
    id: number;
    name: string;
    category: string;
    counts: TopicCounts;
}

export interface KnowledgeFilters {
    q: string;
    category: string;
    company: string;
    role: string;
    scope: KnowledgeScope;
}

export interface NavigationTopic {
    id: number;
    name: string;
    postings: number;
}

export interface NavigationCategory {
    name: string;
    topics: NavigationTopic[];
}

export interface Navigation {
    categories: NavigationCategory[];
}

export interface Pagination {
    page: number;
    per_page: number;
    total: number;
    last_page: number;
}

export interface IndexPage {
    filters: KnowledgeFilters;
    remaining: number;
    pending_count: number;
    navigation: Navigation;
    categories: string[];
    topics: TopicSummary[];
    pagination: Pagination;
}

export interface EvidencePassage {
    heading: string | null;
    quote: string;
    version: string | null;
    group: string | null;
}

export interface EvidenceRow {
    pipeline_id: number;
    company: string | null;
    title: string | null;
    evaluated_at: string;
    intent: string;
    passages: EvidencePassage[];
}

export interface TitleMatchRow {
    pipeline_id: number;
    company: string | null;
    title: string | null;
    evaluated_at: string;
}

export interface TitleMatches {
    rows: TitleMatchRow[];
    pagination: Pagination;
}

export interface TopicLink {
    id: number;
    name: string;
}

export interface ResourceView {
    id: number;
    kind: string;
    title: string;
    url: string;
}

export type ChapterKind = 'outline' | 'lesson';

export type ChapterDisplayState = 'ready' | 'pending' | 'failed' | 'retryable';

export type ChapterAuthorship = 'manual' | 'generated' | 'edited_generated';

export interface OutlineObjectiveView {
    objective: string;
    chapter_id: number | null;
}

export interface OutlineView {
    id: number;
    state: ChapterDisplayState;
    objectives: OutlineObjectiveView[];
    model: string | null;
    generated_at: string | null;
}

export interface ChapterSummaryView {
    id: number;
    kind: ChapterKind;
    objective: string | null;
    state: ChapterDisplayState;
    title: string | null;
    revision: number;
}

export interface LessonExample {
    explanation: string;
    code?: string | null;
}

export interface LessonContent {
    kind: 'lesson';
    explanation: string;
    examples: LessonExample[];
    exercise: string;
    solution: string;
}

export interface ChapterView {
    id: number;
    kind: 'lesson';
    objective: string;
    title: string;
    content: LessonContent;
    authorship: ChapterAuthorship;
    model: string | null;
    generated_at: string | null;
    edited_at: string | null;
    revision: number;
}

export interface EvidenceScroll {
    data: EvidenceRow[];
}

export interface ShowPage {
    categories: string[];
    filters: KnowledgeFilters;
    remaining: number;
    pending_count: number;
    navigation: Navigation;
    topic: TopicSummary;
    evidence: EvidenceScroll;
    paths: TopicLink[][];
    resources: ResourceView[];
    pagination: Pagination;
    title_matches: TitleMatches;
    ai_configured: boolean;
    outline: OutlineView | null;
    chapters: ChapterSummaryView[];
    chapter: ChapterView | null;
}

export interface KnowledgeExcerpt {
    pipeline_id: number;
    extraction_id: number;
    company: string | null;
    title: string | null;
    evaluated_at: string;
    intent: string;
    heading: string | null;
    quote: string;
    version: string | null;
    group: string | null;
}

export interface Suggestion {
    id: number;
    name: string;
    category: string;
    counts: TopicCounts;
    excerpts: KnowledgeExcerpt[];
    decisions: SuggestionDecision[];
    expires_at: number;
}

export interface Dispute {
    topic_id: number;
    topic_name: string;
    topic_category: string;
    pipeline_id: number;
    extraction_id: number;
    company: string | null;
    title: string | null;
    evaluated_at: string;
    intent: string;
    excerpts: KnowledgeExcerpt[];
    decisions: KnowledgeReviewDecision[];
    expires_at: number;
}

export interface MergeTarget {
    id: number;
    name: string;
    category: string;
}

export interface SuggestionsPage {
    categories: string[];
    filters: KnowledgeFilters;
    remaining: number;
    pending_count: number;
    navigation: Navigation;
    suggestions: Suggestion[];
    disputes: Dispute[];
    merge_targets: MergeTarget[];
    pagination: Pagination;
    dispute_pagination: Pagination;
    server_now: number;
    next_expiry: number | null;
    cleanup_snapshot: string;
}

export interface SettingsCategoryRow {
    id: number;
    name: string;
    source_label: string | null;
    is_fallback: boolean;
    member_count: number;
}

export interface SettingsSubjectRow {
    id: number;
    name: string;
    category_id: number;
    category: string;
    status: 'accepted' | 'pending' | 'dismissed';
    archived: boolean;
    aliases: string[];
    recognize_versions: boolean;
    case_sensitive: boolean;
    require_review: boolean;
}

export interface SettingsSubjectTarget {
    id: number;
    name: string;
}

export interface ArchiveImpact {
    aliases: number;
    links: number;
    relations: number;
    resources: number;
    outlines: number;
    lessons: number;
}

export interface SettingsArchiveRow {
    kind: 'subject' | 'chapter';
    id: number;
    name: string;
    detail: string;
    archived_at: string | null;
    revision: number;
    parent_archived: boolean;
    impact: ArchiveImpact;
}

export interface SettingsChapterRow {
    id: number;
    topic_id: number;
    subject: string;
    title: string;
    objective: string;
    source: ChapterAuthorship;
    state: ChapterDisplayState | 'archived';
    revision: number;
}

export interface SettingsReindex {
    run_id: number;
    after_id: number;
    through_id: number | null;
    remaining: number;
    stale: boolean;
}

export interface KnowledgeConflictOwner {
    id: number;
    name: string;
    state: 'accepted' | 'pending' | 'dismissed' | 'archived';
    action: 'edit' | 'review' | 'reclaim' | 'restore';
}

export interface KnowledgeConflict {
    field: string;
    message: string;
    owner: KnowledgeConflictOwner;
}

export interface SettingsPage {
    filters: KnowledgeFilters;
    pending_count: number;
    navigation: Navigation;
    section: string;
    revision: number;
    categories: string[];
    rows: SettingsCategoryRow[];
    subjects: SettingsSubjectRow[];
    subject_pagination: Pagination;
    selected_subject: SettingsSubjectRow | null;
    subject_targets: SettingsSubjectTarget[];
    chapters: SettingsChapterRow[];
    chapter_pagination: Pagination;
    selected_chapter: ChapterView | null;
    chapter_objective: string | null;
    archive: SettingsArchiveRow[];
    archive_pagination: Pagination;
    reindex: SettingsReindex;
    knowledge_conflict?: KnowledgeConflict | null;
}

export type KnowledgePageProps = IndexPage;
export type KnowledgeShowProps = ShowPage;
export type KnowledgeSuggestionsProps = SuggestionsPage;
export type KnowledgeSettingsProps = SettingsPage;
