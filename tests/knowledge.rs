use app::actions::knowledge as knowledge_actions;
#[cfg(not(feature = "standalone"))]
use app::actions::knowledge_cleanup;
#[cfg(not(feature = "standalone"))]
use app::models::{ChapterKind, ChapterState, KnowledgeChapter, User};
use app::models::{
    Confidence, Cv, Decision, Evaluation, Finding, Importance, Intent, JobPayload, KnowledgeCategory,
    KnowledgeExtraction, KnowledgeResource, KnowledgeTopic, KnowledgeTopicAlias, KnowledgeTopicRelation, Match,
    Observation, PageType, Passage, Pipeline, PipelineStatus, RequirementMatch, Scan, TopicEvidence, TopicStatus,
};
use app::services::job_scan::ai::ScoreMode;
#[cfg(not(feature = "standalone"))]
use app::services::job_scan::ai::{AiError, ExtractedJob, PageExtraction, ScoredJob};
#[cfg(not(feature = "standalone"))]
use app::services::job_scan::fetch::{FetchError, FetchedPage};
#[cfg(not(feature = "standalone"))]
use app::services::job_scan::source::JobSource;
#[cfg(not(feature = "standalone"))]
use app::services::job_scan::{Outcome, ScanOptions, scan_url};
use app::services::knowledge::extraction::{EXTRACTION_CONTRACT, fingerprint, prepare};
#[cfg(not(feature = "standalone"))]
use app::services::knowledge::handbook::Content;
use app::services::knowledge::{
    Catalog, Field, Mention, aggregate_intent, classify, classify_anchors, enabled, key, push_passage, select_passages,
};
use laravel::db;
use laravel::http::client;
use laravel::model::{create, joined, update};
use laravel::testing::prelude::*;
use serde::Deserialize;
use serde_json::json;
use std::collections::{HashMap, HashSet};
#[cfg(not(feature = "standalone"))]
use std::sync::Arc;
#[cfg(not(feature = "standalone"))]
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
#[cfg(not(feature = "standalone"))]
use std::time::Duration;
use std::time::Instant;

mod support;

#[cfg(not(feature = "standalone"))]
use support::ai_http::{CapturedRequest, serve_dynamic};

fn sqlite() -> Application {
    app::testing::configure()
        .with_env("DATABASE_URL", "sqlite::memory:")
        .create()
}

async fn category_id(name: &str) -> i64 {
    KnowledgeCategory::first_where(KnowledgeCategory::name.eq(name))
        .await
        .expect("category lookup")
        .expect("seeded category")
        .id
}

async fn accepted_subject(name: &str, category: &str, aliases: &[&str]) -> laravel::Result<KnowledgeTopic> {
    let topic = create!(KnowledgeTopic {
        name,
        category_id: category_id(category).await,
        status: TopicStatus::Accepted,
    })
    .await?;
    for alias in aliases {
        create!(KnowledgeTopicAlias {
            key: key(alias),
            topic_id: topic.id,
            spelling: alias.to_string(),
        })
        .await?;
    }
    Ok(topic)
}

#[laravel::test(app = sqlite)]
async fn knowledge_catalog_migrates_on_sqlite(_app: Application) -> laravel::Result<()> {
    assert!(enabled()?);
    let vault_table_count: i64 = db::query!(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name IN (
            'knowledge_topics', 'knowledge_topic_aliases', 'knowledge_topic_relations',
            'knowledge_resources', 'knowledge_extractions', 'knowledge_topic_pipeline'
        )"
    )
    .scalar()
    .await?
    .unwrap();
    assert_eq!(vault_table_count, 6);
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_management_schema(_app: Application) -> laravel::Result<()> {
    use app::models::KnowledgeCategory;
    let categories = KnowledgeCategory::all().await?;
    assert_eq!(categories.len(), 7);
    let names: Vec<&str> = categories.iter().map(|category| category.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "Languages",
            "Frameworks and runtimes",
            "Databases",
            "Infrastructure",
            "Engineering practices",
            "Professional skills",
            "Other",
        ]
    );
    let fallback_id: i64 = db::query!("SELECT fallback_category_id FROM knowledge_catalog_state WHERE id = 1")
        .scalar()
        .await?
        .unwrap();
    let fallback = KnowledgeCategory::find(fallback_id).await?.unwrap();
    assert_eq!(fallback.name, "Other");
    assert_eq!(fallback.source_label.as_deref(), Some("Other"));

    let catalog = Catalog::load().await?;
    assert_eq!(catalog.revision(), 1);
    let rust = catalog.lookup("Rust").unwrap();
    assert!(rust.recognize_versions);
    assert!(!rust.professional);
    assert_eq!(rust.seed_key.as_deref(), Some("rust"));
    assert_eq!(catalog.category_name(rust.category_id), Some("Languages"));
    let mentoring = catalog.lookup("Mentoring").unwrap();
    assert!(mentoring.professional);
    assert!(!mentoring.recognize_versions);
    assert_eq!(mentoring.seed_key.as_deref(), Some("mentoring"));
    assert_eq!(
        catalog.category_name(mentoring.category_id),
        Some("Professional skills")
    );
    let go = catalog.lookup("Go").unwrap();
    assert_eq!(go.seed_key.as_deref(), Some("go"));

    // Null and unknown category references are rejected at the database.
    let null_reference = db::query!(
        "INSERT INTO knowledge_topics (name, category_id, status, created_at, updated_at) \
         VALUES ('Missing category', NULL, 'accepted', 1, 1)"
    )
    .insert()
    .await;
    assert!(null_reference.is_err(), "null category_id must be rejected");
    let unknown_reference = db::query!(
        "INSERT INTO knowledge_topics (name, category_id, status, created_at, updated_at) \
         VALUES ('Unknown category', 99999, 'accepted', 1, 1)"
    )
    .insert()
    .await;
    assert!(unknown_reference.is_err(), "unknown category_id must be rejected");
    let mut updated = KnowledgeTopic::find_or_fail(rust.id).await?;
    update!(updated {
        case_sensitive: true,
        require_review: true,
    })
    .await?;
    let stored = KnowledgeTopic::find_or_fail(rust.id).await?;
    assert!(stored.case_sensitive);
    assert!(stored.require_review);
    assert!(stored.archived_at.is_none());
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_catalog_shares_names_and_paths(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    assert_eq!(
        catalog.lookup(" K8s ").unwrap().id,
        catalog.lookup("Kubernetes").unwrap().id
    );
    assert_eq!(catalog.lookup("machine\tLearning").unwrap().name, "Machine Learning");
    assert!(catalog.lookup("OpenTofu").is_none());
    let postgres = catalog.lookup("Postgres").unwrap();
    assert_eq!(postgres.name, "PostgreSQL");
    let postgres_parent_count = KnowledgeTopicRelation::query()
        .filter(KnowledgeTopicRelation::child_id.eq(postgres.id))
        .count()
        .await?;
    assert_eq!(postgres_parent_count, 3);

    for (parent, children) in [
        (
            "Rust",
            &["Ownership", "Lifetimes", "Async programming", "PostgreSQL"][..],
        ),
        ("Async programming", &["Tokio"]),
        ("Python", &["Python fundamentals", "PostgreSQL"]),
        ("Laravel", &["Queues", "PostgreSQL"]),
    ] {
        let ids = KnowledgeTopicRelation::query()
            .filter(KnowledgeTopicRelation::parent_id.eq(catalog.lookup(parent).unwrap().id))
            .order_by(KnowledgeTopicRelation::position)
            .pluck(KnowledgeTopicRelation::child_id)
            .await?;
        assert_eq!(
            ids,
            children
                .iter()
                .map(|name| catalog.lookup(name).unwrap().id)
                .collect::<Vec<_>>()
        );
    }

    let collision = db::transaction(async |_| {
        create!(KnowledgeTopicAlias {
            key: "rust",
            spelling: "RUST",
            topic_id: postgres.id
        })
        .await
    })
    .await;
    assert!(collision.is_err());
    Ok(())
}

#[test]
fn knowledge_catalog_normalizes_unicode_without_losing_technical_punctuation() {
    assert_eq!(key(" \tCAFE\u{301}\u{a0} \nÉCOLE "), "café école");
    assert_eq!(key("C C++ C# .NET Node.js CI/CD"), "c c++ c# .net node.js ci/cd");
}

fn knowledge_job(title: Option<&str>, description: Option<&str>) -> JobPayload {
    JobPayload {
        title: title.map(str::to_string),
        company: Some("Acme".into()),
        location: None,
        description: description.map(str::to_string),
        employment_type: None,
        salary: None,
        posted_at: None,
        apply_url: None,
        page_type: PageType::Job,
        raw_text: String::new(),
        extra: Default::default(),
    }
}

fn mention_text<'a>(job: &'a JobPayload, mention: &Mention) -> &'a str {
    let text = match mention.field {
        Field::Title => job.title.as_deref().unwrap_or_default(),
        Field::Description => job.description.as_deref().unwrap_or_default(),
    };
    &text[mention.span.clone()]
}

#[laravel::test(app = sqlite)]
async fn knowledge_tokens_keep_technical_names(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let text = "C++, C#, .NET, Node.js, CI/CD; JavaScript and Machine Learning";
    let mentions = catalog.mentions(&knowledge_job(None, Some(text)));
    let spellings: Vec<_> = mentions.iter().map(|mention| &text[mention.span.clone()]).collect();
    assert_eq!(
        spellings,
        [
            "C++",
            "C#",
            ".NET",
            "Node.js",
            "CI/CD",
            "JavaScript",
            "Machine Learning"
        ]
    );
    assert!(mentions.iter().all(|mention| mention.field == Field::Description));
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_tokens_keep_terms_delimited_by_technical_punctuation(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    for (text, expected) in [
        ("C/C++", &["C", "C++"][..]),
        ("Node.js/Express", &["Node.js"][..]),
        ("Machine Learning/Python", &["Machine Learning", "Python"][..]),
        ("C++/C#/CI/CD and .NET", &["C++", "C#", "CI/CD", ".NET"][..]),
    ] {
        let mentions = catalog.mentions(&knowledge_job(None, Some(text)));
        let spellings: Vec<_> = mentions.iter().map(|mention| &text[mention.span.clone()]).collect();
        assert_eq!(spellings, expected, "{text}");
    }

    let text = "C++17/Python 3.12";
    let mentions = catalog.mentions(&knowledge_job(None, Some(text)));
    let versions: Vec<_> = mentions
        .iter()
        .map(|mention| (&text[mention.span.clone()], mention.version.as_deref().unwrap()))
        .collect();
    assert_eq!(versions, [("C++", "17"), ("Python", "3.12")]);
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_tokens_versions(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let text = "C++17 and Python 3.12";
    let mentions = catalog.mentions(&knowledge_job(None, Some(text)));
    let versions: Vec<_> = mentions
        .iter()
        .map(|mention| (&text[mention.span.clone()], mention.version.as_deref().unwrap()))
        .collect();
    assert_eq!(versions, [("C++", "17"), ("Python", "3.12")]);

    let unversioned = "Machine Learning 2 and Rust 2021";
    let mentions = catalog.mentions(&knowledge_job(None, Some(unversioned)));
    let versions: Vec<_> = mentions
        .iter()
        .map(|mention| (&unversioned[mention.span.clone()], mention.version.as_deref()))
        .collect();
    assert_eq!(versions, [("Machine Learning", None), ("Rust", Some("2021"))]);
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_tokens_original_bytes(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let text = "🚀 Cafe\u{301} — K8s";
    let mentions = catalog.mentions(&knowledge_job(None, Some(text)));
    assert_eq!(mentions.len(), 1);
    let mention = &mentions[0];
    assert_eq!(&text[mention.span.clone()], "K8s");
    assert_eq!(catalog.lookup("K8s").unwrap().id, mention.topic_id);
    assert_eq!(key("Cafe\u{301}"), key("Café"));

    let list = "Machine\n• Learning";
    assert!(catalog.mentions(&knowledge_job(None, Some(list))).is_empty());
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_tokens_scan_scope_aliases_and_repeats(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let mut job = knowledge_job(Some("Rust Engineer"), Some("Python fundamentals and K8s"));
    job.company = Some("Rust Company".into());
    job.location = Some("Postgres City".into());
    job.raw_text = "C++ Docker Java".into();
    job.extra.insert("html".into(), json!("<p>Go</p>"));
    let mentions = catalog.mentions(&job);
    let found: Vec<_> = mentions
        .iter()
        .map(|mention| (mention.field, mention_text(&job, mention)))
        .collect();
    assert_eq!(
        found,
        [
            (Field::Title, "Rust"),
            (Field::Description, "Python fundamentals"),
            (Field::Description, "K8s"),
        ]
    );
    assert_eq!(catalog.lookup("Python fundamentals").unwrap().id, mentions[1].topic_id);

    let repeated = "Postgres, PostgreSQL and Postgres";
    let mentions = catalog.mentions(&knowledge_job(None, Some(repeated)));
    let spellings: Vec<_> = mentions.iter().map(|mention| &repeated[mention.span.clone()]).collect();
    assert_eq!(spellings, ["Postgres", "PostgreSQL", "Postgres"]);
    assert!(mentions.iter().all(|mention| mention.topic_id == mentions[0].topic_id));
    assert_eq!(catalog.lookup("PostgreSQL").unwrap().id, mentions[0].topic_id);
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_tokens_keep_original_clause_and_heading_ranges(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let text =
        "Required:\n• Rust or Go\n• No Docker experience required; Docker familiarity is a plus.\nPreferred:\n• K8s";
    let mentions = catalog.mentions(&knowledge_job(None, Some(text)));
    let clauses: Vec<_> = mentions.iter().map(|mention| &text[mention.clause.clone()]).collect();
    assert_eq!(
        clauses,
        [
            "Rust or Go",
            "Rust or Go",
            "No Docker experience required",
            "Docker familiarity is a plus.",
            "K8s",
        ]
    );
    let headings: Vec<_> = mentions
        .iter()
        .map(|mention| mention.heading.as_ref().map(|range| &text[range.clone()]))
        .collect();
    assert_eq!(
        headings,
        [
            Some("Required:"),
            Some("Required:"),
            Some("Required:"),
            Some("Required:"),
            Some("Preferred:"),
        ]
    );
    Ok(())
}

fn finding<'a>(findings: &'a [Finding], term: &str) -> Option<&'a Finding> {
    findings.iter().find(|finding| finding.term == term)
}

fn first_passage<'a>(findings: &'a [Finding], term: &str) -> &'a Passage {
    &finding(findings, term)
        .unwrap_or_else(|| panic!("missing finding for {term}"))
        .passages[0]
}

#[laravel::test(app = sqlite)]
async fn knowledge_context_scope(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let text = "Required:\n• Rust or Go\n• PostgreSQL\nPreferred:\n• K8s";
    let job = knowledge_job(None, Some(text));
    let findings = classify(&catalog, &job, &[]);
    let labels: Vec<_> = findings
        .iter()
        .map(|finding| (finding.term.as_str(), finding.intent.as_str()))
        .collect();
    assert_eq!(
        labels,
        [
            ("Rust", "alternative"),
            ("Go", "alternative"),
            ("PostgreSQL", "required"),
            ("Kubernetes", "preferred")
        ]
    );

    let rust = first_passage(&findings, "Rust");
    let go = first_passage(&findings, "Go");
    assert_eq!(rust.group, go.group);
    assert!(rust.group.is_some());
    assert_eq!(&text[rust.span.clone()], "Rust or Go");
    assert_eq!(rust.excerpt, "Rust or Go");
    assert_eq!(&text[rust.group.clone().unwrap()], "Rust or Go");

    let postgres = &finding(&findings, "PostgreSQL").unwrap().passages[0];
    assert_eq!(postgres.excerpt, "PostgreSQL");
    assert_eq!(
        postgres.heading.as_ref().map(|range| &text[range.clone()]),
        Some("Required:")
    );
    let kubernetes = &finding(&findings, "Kubernetes").unwrap().passages[0];
    assert_eq!(
        kubernetes.heading.as_ref().map(|range| &text[range.clone()]),
        Some("Preferred:")
    );
    assert_eq!(kubernetes.excerpt, "K8s");
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_context_headings(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let text = "Requirements\n• Rust\n• PostgreSQL\nNice to have\n• K8s\nResponsibilities\n• Mentor junior engineers";
    let job = knowledge_job(None, Some(text));
    let findings = classify(&catalog, &job, &[]);
    let labels: Vec<_> = findings
        .iter()
        .map(|finding| (finding.term.as_str(), finding.intent.as_str()))
        .collect();
    assert_eq!(
        labels,
        [
            ("Rust", "required"),
            ("PostgreSQL", "required"),
            ("Kubernetes", "preferred"),
            ("Mentoring", "responsibility")
        ]
    );
    for (term, heading) in [
        ("Rust", "Requirements"),
        ("PostgreSQL", "Requirements"),
        ("Kubernetes", "Nice to have"),
        ("Mentoring", "Responsibilities"),
    ] {
        let passage = &finding(&findings, term).unwrap().passages[0];
        assert_eq!(
            passage.heading.as_ref().map(|range| &text[range.clone()]),
            Some(heading),
            "{term}"
        );
    }

    let override_text = "Requirements:\n• Rust\n• K8s is a plus";
    let findings = classify(&catalog, &knowledge_job(None, Some(override_text)), &[]);
    assert_eq!(first_passage(&findings, "Rust").intent, Intent::Required);
    assert_eq!(first_passage(&findings, "Kubernetes").intent, Intent::Preferred);
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_context_negation(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let job = knowledge_job(
        None,
        Some("No Docker experience required; Docker familiarity is a plus."),
    );
    let findings = classify(&catalog, &job, &[]);
    let docker = finding(&findings, "Docker").unwrap();
    assert_eq!(docker.intent, Intent::Preferred);
    assert!(docker.passages.iter().any(|passage| passage.intent == Intent::Excluded));
    assert!(
        docker
            .passages
            .iter()
            .any(|passage| passage.intent == Intent::Preferred)
    );

    for (description, term) in [("go the extra mile", "Go"), ("remove rust from metal", "Rust")] {
        let findings = classify(&catalog, &knowledge_job(None, Some(description)), &[]);
        assert!(finding(&findings, term).is_none(), "{description}");
    }

    let go_hints = [Observation {
        term: "Go".into(),
        category: "Languages".into(),
        intent: Intent::Required,
        evidence: "go the extra mile".into(),
    }];
    let findings = classify(&catalog, &knowledge_job(None, Some("go the extra mile")), &go_hints);
    assert!(finding(&findings, "Go").is_none());

    let angular_job = knowledge_job(None, Some("We migrated away from Angular."));
    let hints = [Observation {
        term: "Angular".into(),
        category: "Frameworks and runtimes".into(),
        intent: Intent::Required,
        evidence: "We migrated away from Angular.".into(),
    }];
    let findings = classify(&catalog, &angular_job, &hints);
    let angular = finding(&findings, "Angular").expect("verified hint supplies the surface phrase");
    assert_eq!(angular.intent, Intent::Excluded);
    assert_eq!(angular.category, "Frameworks and runtimes");
    assert_eq!(angular.passages[0].excerpt, "We migrated away from Angular.");

    let findings = classify(&catalog, &knowledge_job(Some("Rust engineer"), None), &[]);
    let rust = finding(&findings, "Rust").expect("title identifies the subject");
    assert_eq!(rust.intent, Intent::Mention);
    assert_eq!(rust.passages[0].field, Field::Title);
    assert_eq!(rust.passages[0].excerpt, "Rust engineer");

    let findings = classify(&catalog, &knowledge_job(None, Some("Mentor junior engineers")), &[]);
    let mentoring = finding(&findings, "Mentoring").expect("mentoring responsibility");
    assert_eq!(mentoring.intent, Intent::Responsibility);
    assert_eq!(mentoring.passages[0].excerpt, "Mentor junior engineers");

    let cues = knowledge_job(
        None,
        Some("Must know Rust. You will mentor junior engineers. No prior Go experience necessary."),
    );
    let findings = classify(&catalog, &cues, &[]);
    assert_eq!(first_passage(&findings, "Rust").intent, Intent::Required);
    assert_eq!(first_passage(&findings, "Mentoring").intent, Intent::Responsibility);
    assert_eq!(first_passage(&findings, "Go").intent, Intent::Excluded);

    let contradiction = knowledge_job(None, Some("Rust required.\nRust is not required."));
    let findings = classify(&catalog, &contradiction, &[]);
    let rust = finding(&findings, "Rust").unwrap();
    assert_eq!(rust.intent, Intent::Review);
    assert!(rust.passages.iter().any(|passage| passage.intent == Intent::Required));
    assert!(rust.passages.iter().any(|passage| passage.intent == Intent::Excluded));

    let no_docker_hint = [Observation {
        term: "Docker".into(),
        category: "Infrastructure".into(),
        intent: Intent::Required,
        evidence: "No Docker experience required".into(),
    }];
    let findings = classify(
        &catalog,
        &knowledge_job(None, Some("No Docker experience required.")),
        &no_docker_hint,
    );
    assert_eq!(finding(&findings, "Docker").unwrap().intent, Intent::Excluded);
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_context_professional_comes_from_stored_flag(_app: Application) -> laravel::Result<()> {
    let roadmapping = create!(KnowledgeTopic {
        name: "Roadmapping",
        category_id: category_id("Other").await,
        status: TopicStatus::Accepted,
        professional: true,
    })
    .await?;
    create!(KnowledgeTopicAlias {
        key: "roadmapping",
        topic_id: roadmapping.id,
        spelling: "Roadmapping",
    })
    .await?;

    let catalog = Catalog::load().await?;
    // The stored professional flag wins even when the category name says otherwise.
    let findings = classify(&catalog, &knowledge_job(None, Some("Roadmapping")), &[]);
    assert_eq!(
        finding(&findings, "Roadmapping").unwrap().intent,
        Intent::Responsibility
    );

    // The category name alone no longer implies the rule.
    let stakeholder = catalog.lookup("Stakeholder communication").unwrap();
    let mut stored = KnowledgeTopic::find_or_fail(stakeholder.id).await?;
    update!(stored { professional: false }).await?;
    let catalog = Catalog::load().await?;
    let findings = classify(&catalog, &knowledge_job(None, Some("Stakeholder communication")), &[]);
    assert_eq!(
        finding(&findings, "Stakeholder communication").unwrap().intent,
        Intent::Mention
    );
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_context_hints_and_consolidation(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let text = "Experience with OpenTofu is a plus. opentofu is a plus. K8s required. Kubernetes preferred.";
    let hints = [
        Observation {
            term: "OpenTofu".into(),
            category: "Infrastructure".into(),
            intent: Intent::Preferred,
            evidence: "Experience with OpenTofu is a plus.".into(),
        },
        Observation {
            term: "opentofu".into(),
            category: "Infrastructure".into(),
            intent: Intent::Preferred,
            evidence: "opentofu is a plus.".into(),
        },
    ];
    let job = knowledge_job(None, Some(text));
    let findings = classify(&catalog, &job, &hints);
    let open_tofu = finding(&findings, "OpenTofu").unwrap();
    assert_eq!(open_tofu.category, "Infrastructure");
    assert_eq!(open_tofu.intent, Intent::Preferred);
    assert_eq!(findings.iter().filter(|finding| finding.term == "OpenTofu").count(), 1);
    assert_eq!(open_tofu.passages.len(), 2);
    assert_eq!(open_tofu.passages[0].excerpt, "Experience with OpenTofu is a plus.");
    assert_eq!(open_tofu.passages[1].excerpt, "opentofu is a plus.");
    assert_eq!(open_tofu.passages[0].field, Field::Description);
    assert_eq!(&text[open_tofu.passages[0].span.clone()], open_tofu.passages[0].excerpt);

    let kubernetes = finding(&findings, "Kubernetes").unwrap();
    assert_eq!(kubernetes.intent, Intent::Required);
    assert_eq!(kubernetes.passages.len(), 2);
    assert_eq!(
        kubernetes
            .passages
            .iter()
            .map(|passage| passage.excerpt.as_str())
            .collect::<Vec<_>>(),
        ["K8s required.", "Kubernetes preferred."]
    );

    let unknown = knowledge_job(None, Some("Experience with OpenTofu is a plus."));
    let hint = [Observation {
        term: "OpenTofu".into(),
        category: "Cloud tools".into(),
        intent: Intent::Preferred,
        evidence: "Experience with OpenTofu is a plus.".into(),
    }];
    let findings = classify(&catalog, &unknown, &hint);
    assert_eq!(finding(&findings, "OpenTofu").unwrap().category, "Other");

    let findings = classify(&catalog, &unknown, &[]);
    assert!(finding(&findings, "OpenTofu").is_none());

    let supplied_job = knowledge_job(None, Some("We use OpenTofu daily."));
    let supplied_hint = [Observation {
        term: "OpenTofu".into(),
        category: "Infrastructure".into(),
        intent: Intent::Required,
        evidence: "We use OpenTofu daily.".into(),
    }];
    let findings = classify(&catalog, &supplied_job, &supplied_hint);
    assert_eq!(finding(&findings, "OpenTofu").unwrap().intent, Intent::Required);

    let conflicting_job = knowledge_job(None, Some("Experience with OpenTofu is a plus."));
    let conflicting_hint = [Observation {
        term: "OpenTofu".into(),
        category: "Infrastructure".into(),
        intent: Intent::Required,
        evidence: "Experience with OpenTofu is a plus.".into(),
    }];
    let findings = classify(&catalog, &conflicting_job, &conflicting_hint);
    assert_eq!(finding(&findings, "OpenTofu").unwrap().intent, Intent::Review);

    let alias_text =
        "K8s required. Kubernetes required. K8s required. Kubernetes required. K8s required. Kubernetes required.";
    let findings = classify(&catalog, &knowledge_job(None, Some(alias_text)), &[]);
    let kubernetes = finding(&findings, "Kubernetes").unwrap();
    assert_eq!(
        findings.iter().filter(|finding| finding.term == "Kubernetes").count(),
        1
    );
    assert!(kubernetes.passages.len() <= 5);
    assert_eq!(kubernetes.intent, Intent::Required);
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_context_alternative_group_ends_before_comma_continuation(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let text = "Rust or Go, PostgreSQL required.";
    let job = knowledge_job(None, Some(text));
    let findings = classify(&catalog, &job, &[]);
    let labels: Vec<_> = findings
        .iter()
        .map(|finding| (finding.term.as_str(), finding.intent.as_str()))
        .collect();
    assert_eq!(
        labels,
        [
            ("Rust", "alternative"),
            ("Go", "alternative"),
            ("PostgreSQL", "required")
        ]
    );
    let rust = first_passage(&findings, "Rust");
    let go = first_passage(&findings, "Go");
    assert_eq!(rust.group, go.group);
    assert_eq!(&text[rust.group.clone().unwrap()], "Rust or Go");
    assert_eq!(rust.excerpt, text);
    assert_eq!(finding(&findings, "PostgreSQL").unwrap().passages[0].group, None);
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_context_exclusion_stays_in_clause(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let text = "Docker is not required and Kubernetes is required.";
    let job = knowledge_job(None, Some(text));
    let findings = classify(&catalog, &job, &[]);
    assert_eq!(finding(&findings, "Docker").unwrap().intent, Intent::Excluded);
    assert_eq!(finding(&findings, "Kubernetes").unwrap().intent, Intent::Required);
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_context_local_cues_respect_clauses(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let findings = classify(
        &catalog,
        &knowledge_job(None, Some("Rust is required, but not preferred.")),
        &[],
    );
    assert_eq!(finding(&findings, "Rust").unwrap().intent, Intent::Required);

    let findings = classify(
        &catalog,
        &knowledge_job(None, Some("Rust required, preferred experience with Go.")),
        &[],
    );
    assert_eq!(finding(&findings, "Rust").unwrap().intent, Intent::Required);
    assert_eq!(finding(&findings, "Go").unwrap().intent, Intent::Preferred);
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_context_benefit_and_responsibility_sections(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let benefits = "Benefits:\n• You will receive mentoring from senior engineers.";
    let job = knowledge_job(None, Some(benefits));
    let findings = classify(&catalog, &job, &[]);
    let mentoring = finding(&findings, "Mentoring").unwrap();
    assert_eq!(mentoring.intent, Intent::Mention);
    assert_eq!(
        mentoring.passages[0]
            .heading
            .as_ref()
            .map(|range| &benefits[range.clone()]),
        Some("Benefits:")
    );

    let legacy = "Legacy:\n• You will use Rust.";
    let findings = classify(&catalog, &knowledge_job(None, Some(legacy)), &[]);
    assert_eq!(finding(&findings, "Rust").unwrap().intent, Intent::Excluded);

    let findings = classify(
        &catalog,
        &knowledge_job(None, Some("You will mentor junior engineers and build strong teams.")),
        &[],
    );
    assert_eq!(finding(&findings, "Mentoring").unwrap().intent, Intent::Responsibility);
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_context_prose_does_not_reset_heading(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let text = "Requirements:\nJoin us to build reliable systems.\n• Rust\n• PostgreSQL";
    let job = knowledge_job(None, Some(text));
    let findings = classify(&catalog, &job, &[]);
    assert_eq!(finding(&findings, "Rust").unwrap().intent, Intent::Required);
    assert_eq!(finding(&findings, "PostgreSQL").unwrap().intent, Intent::Required);
    for term in ["Rust", "PostgreSQL"] {
        let passage = &finding(&findings, term).unwrap().passages[0];
        assert_eq!(
            passage.heading.as_ref().map(|range| &text[range.clone()]),
            Some("Requirements:"),
            "{term}"
        );
    }
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_context_hint_grounding_technical_boundaries(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let text = "Rust/Go required.";
    let job = knowledge_job(None, Some(text));
    let hints = [Observation {
        term: "Rust".into(),
        category: "Languages".into(),
        intent: Intent::Preferred,
        evidence: text.into(),
    }];
    let findings = classify(&catalog, &job, &hints);
    assert_eq!(finding(&findings, "Rust").unwrap().intent, Intent::Review);
    let go = finding(&findings, "Go").unwrap();
    assert_eq!(go.intent, Intent::Alternative);
    assert_eq!(&text[go.passages[0].group.clone().unwrap()], "Rust/Go");

    let text = "C++17 required.";
    let job = knowledge_job(None, Some(text));
    let hints = [Observation {
        term: "C++".into(),
        category: "Languages".into(),
        intent: Intent::Preferred,
        evidence: text.into(),
    }];
    let findings = classify(&catalog, &job, &hints);
    let cpp = finding(&findings, "C++").unwrap();
    assert_eq!(cpp.intent, Intent::Review);
    assert_eq!(cpp.passages[0].version.as_deref(), Some("17"));
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_context_local_cues_override_explicit_sections(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let stack = "Our stack:\n• Rust preferred.";
    let findings = classify(&catalog, &knowledge_job(None, Some(stack)), &[]);
    let rust = finding(&findings, "Rust").unwrap();
    assert_eq!(rust.intent, Intent::Preferred);
    assert_eq!(
        rust.passages[0].heading.as_ref().map(|range| &stack[range.clone()]),
        Some("Our stack:")
    );

    let benefits = "Benefits:\n• Rust required.";
    let findings = classify(&catalog, &knowledge_job(None, Some(benefits)), &[]);
    assert_eq!(finding(&findings, "Rust").unwrap().intent, Intent::Required);

    let mentor = "Benefits:\n• You will mentor junior engineers.";
    let findings = classify(&catalog, &knowledge_job(None, Some(mentor)), &[]);
    let mentoring = finding(&findings, "Mentoring").unwrap();
    assert_eq!(mentoring.intent, Intent::Responsibility);
    assert_eq!(
        mentoring.passages[0]
            .heading
            .as_ref()
            .map(|range| &mentor[range.clone()]),
        Some("Benefits:")
    );
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_context_colon_prose_does_not_reset_heading(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let text = "Requirements:\nJoin us to build reliable systems:\n• Rust";
    let findings = classify(&catalog, &knowledge_job(None, Some(text)), &[]);
    let rust = finding(&findings, "Rust").unwrap();
    assert_eq!(rust.intent, Intent::Required);
    let passage = rust.passages.iter().find(|passage| passage.excerpt == "Rust").unwrap();
    assert_eq!(
        passage.heading.as_ref().map(|range| &text[range.clone()]),
        Some("Requirements:")
    );
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_context_unrelated_clause_cue_does_not_attach(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let text = "Rust is required, and a degree is a plus.";
    let findings = classify(&catalog, &knowledge_job(None, Some(text)), &[]);
    let rust = finding(&findings, "Rust").unwrap();
    assert_eq!(rust.intent, Intent::Required);
    assert_eq!(rust.passages[0].excerpt, text);
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_context_conjunction_continuation_cues(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let text = "Docker is not required but is a plus.";
    let findings = classify(&catalog, &knowledge_job(None, Some(text)), &[]);
    let docker = finding(&findings, "Docker").unwrap();
    assert_eq!(docker.intent, Intent::Preferred);
    assert_eq!(docker.passages[0].excerpt, text);
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_context_long_and_punctuated_semantic_headings(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    for heading in ["What we're looking for in this role:", "Requirements (Rust, Go, etc.):"] {
        let text = format!("{heading}\n• Rust");
        let findings = classify(&catalog, &knowledge_job(None, Some(&text)), &[]);
        let rust = finding(&findings, "Rust").unwrap();
        assert_eq!(rust.intent, Intent::Required, "{heading}");
        let passage = rust
            .passages
            .iter()
            .find(|passage| passage.excerpt == "Rust")
            .unwrap_or_else(|| panic!("missing bullet passage for {heading}"));
        assert_eq!(passage.intent, Intent::Required, "{heading}");
        assert_eq!(
            passage.heading.as_ref().map(|range| &text[range.clone()]),
            Some(heading),
            "{heading}"
        );
    }
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_context_duty_lines_are_not_benefit_receipts(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    for (text, term) in [
        ("You will build services that access PostgreSQL.", "PostgreSQL"),
        ("You will build services that have access to PostgreSQL.", "PostgreSQL"),
        ("You will build services that get PostgreSQL running.", "PostgreSQL"),
        ("You will get PostgreSQL running.", "PostgreSQL"),
        ("You will offer mentoring to junior engineers.", "Mentoring"),
        (
            "You will mentor junior engineers provided by partner teams.",
            "Mentoring",
        ),
        ("You will mentor junior engineers on a funded team.", "Mentoring"),
    ] {
        let findings = classify(&catalog, &knowledge_job(None, Some(text)), &[]);
        let finding = finding(&findings, term).unwrap_or_else(|| panic!("missing {term} for {text}"));
        assert_eq!(finding.intent, Intent::Responsibility, "{text}");
    }
    for text in [
        "Benefits:\n• You will receive mentoring from senior engineers.",
        "Benefits:\n• Mentoring is provided by senior engineers.",
        "Benefits:\n• You will have access to mentoring from senior engineers.",
        "Benefits:\n• You will get mentoring from senior engineers.",
    ] {
        let findings = classify(&catalog, &knowledge_job(None, Some(text)), &[]);
        assert_eq!(
            finding(&findings, "Mentoring").unwrap().intent,
            Intent::Mention,
            "{text}"
        );
    }
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_context_elided_benefit_receipts(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    for text in [
        "Benefits:\n• Free access to mentoring from senior engineers.",
        "Benefits:\n• Free mentoring from senior engineers.",
        "Benefits:\n• Access to mentoring from senior engineers.",
        "Benefits:\n• Receive mentoring from senior engineers.",
        "Benefits:\n• Mentoring provided by senior engineers.",
        "Benefits:\n• Mentoring offered by senior engineers.",
        "Benefits:\n• Mentoring funded by the company.",
    ] {
        let findings = classify(&catalog, &knowledge_job(None, Some(text)), &[]);
        assert_eq!(
            finding(&findings, "Mentoring").unwrap().intent,
            Intent::Mention,
            "{text}"
        );
    }
    for (text, term) in [
        ("Benefits:\n• Mentoring from senior engineers.", "Mentoring"),
        ("Benefits:\n• You will mentor junior engineers.", "Mentoring"),
        (
            "Benefits:\n• You will mentor junior engineers provided by partner teams.",
            "Mentoring",
        ),
        (
            "Benefits:\n• You will build services that access PostgreSQL.",
            "PostgreSQL",
        ),
    ] {
        let findings = classify(&catalog, &knowledge_job(None, Some(text)), &[]);
        let finding = finding(&findings, term).unwrap_or_else(|| panic!("missing {term} for {text}"));
        assert_eq!(finding.intent, Intent::Responsibility, "{text}");
    }
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_context_article_ellipsis_continuation(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    for text in [
        "Docker is not required but a plus.",
        "Docker is not required, but a bonus.",
        "Docker is not required but is a plus.",
    ] {
        let findings = classify(&catalog, &knowledge_job(None, Some(text)), &[]);
        let docker = finding(&findings, "Docker").unwrap();
        assert_eq!(docker.intent, Intent::Preferred, "{text}");
        assert_eq!(docker.passages[0].excerpt, text);
    }
    for text in [
        "Rust is required, and a degree is a plus.",
        "Rust is required, but a degree is a plus.",
        "Rust is required, and a bonus is offered.",
        "Rust required and having a bachelor's degree is preferred.",
        "Rust required and bachelor's degree preferred.",
        "Rust required and possession of a degree is preferred.",
    ] {
        let findings = classify(&catalog, &knowledge_job(None, Some(text)), &[]);
        assert_eq!(finding(&findings, "Rust").unwrap().intent, Intent::Required, "{text}");
    }
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_context_rust_sense_tracks_local_usage(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    for text in ["We use Rust to prevent memory bugs.", "Rust to remove boilerplate."] {
        let job = knowledge_job(None, Some(&format!("Requirements:\n• {text}")));
        let findings = classify(&catalog, &job, &[]);
        let rust = finding(&findings, "Rust").unwrap();
        assert_eq!(rust.intent, Intent::Required);
        assert_eq!(rust.passages[0].excerpt, text);
    }
    let job = knowledge_job(
        None,
        Some("Requirements:\n• Apply rust prevention treatment to metal components."),
    );
    assert!(finding(&classify(&catalog, &job, &[]), "Rust").is_none());
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_context_overlapping_observations(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    for term in ["C++17", "Python 3.12", "Rust or Go", "Alpha Alpha"] {
        let text = if term == "Alpha Alpha" {
            "Alpha Alpha Alpha required.".into()
        } else {
            format!("{term} required.")
        };
        let job = knowledge_job(None, Some(&text));
        let raw = json!([{"term":term,"category":"Other","intent":"required","evidence":text}]);
        let (hints, complete) = app::services::knowledge::observations::ground(&job, Some(&raw));
        assert!(complete);
        let findings = classify(&catalog, &job, &hints.unwrap());
        assert!(!findings.is_empty());
        for result in &findings {
            assert_eq!(result.passages[0].excerpt, text);
        }
        if term == "Alpha Alpha" {
            assert_eq!(findings.len(), 1);
        } else {
            assert_eq!(findings, classify(&catalog, &job, &[]));
        }
    }
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_context_versioned_terms_in_groups(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let text = "Requirements:\n• C++17 or C# required\n• .NET 8 and Node.js preferred";
    let findings = classify(&catalog, &knowledge_job(None, Some(text)), &[]);
    let labels: Vec<_> = findings
        .iter()
        .map(|finding| (finding.term.as_str(), finding.intent.as_str()))
        .collect();
    assert_eq!(
        labels,
        [
            ("C++", "alternative"),
            ("C#", "alternative"),
            (".NET", "preferred"),
            ("Node.js", "preferred")
        ]
    );
    let cpp = first_passage(&findings, "C++");
    let csharp = first_passage(&findings, "C#");
    assert_eq!(cpp.group, csharp.group);
    assert_eq!(&text[cpp.group.clone().unwrap()], "C++17 or C#");
    assert_eq!(cpp.version.as_deref(), Some("17"));
    assert_eq!(first_passage(&findings, ".NET").version.as_deref(), Some("8"));
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_context_optional_is_preferred(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let text = "Requirements:\n• Docker (optional)";
    let findings = classify(&catalog, &knowledge_job(None, Some(text)), &[]);
    let docker = finding(&findings, "Docker").unwrap();
    assert_eq!(docker.intent, Intent::Preferred);
    assert_eq!(docker.passages[0].excerpt, "Docker (optional)");
    Ok(())
}

type ContextCase<'a> = (Option<&'a str>, &'a str, Vec<(&'a str, Intent)>);
type FindingRow = (i64, &'static str, String, Option<String>, usize, usize, String);

#[laravel::test(app = sqlite)]
async fn knowledge_management_context(_app: Application) -> laravel::Result<()> {
    accepted_subject("Artificial Intelligence", "Other", &["Artificial Intelligence", "AI"]).await?;
    let catalog = Catalog::load().await?;

    let cases: Vec<ContextCase<'_>> = vec![
        (
            None,
            "AI and Artificial Intelligence required.",
            vec![("Artificial Intelligence", Intent::Required)],
        ),
        (
            None,
            "Required: AI or Python",
            vec![
                ("Artificial Intelligence", Intent::Alternative),
                ("Python", Intent::Alternative),
            ],
        ),
        (
            None,
            "AI is a plus.",
            vec![("Artificial Intelligence", Intent::Preferred)],
        ),
        (
            None,
            "You will build AI tools.",
            vec![("Artificial Intelligence", Intent::Responsibility)],
        ),
        (
            None,
            "AI required. AI is not required.",
            vec![("Artificial Intelligence", Intent::Review)],
        ),
        (
            None,
            "No AI experience required.",
            vec![("Artificial Intelligence", Intent::Excluded)],
        ),
        (
            None,
            "Benefits: AI training budget",
            vec![("Artificial Intelligence", Intent::Mention)],
        ),
        (None, "Jira", vec![]),
        (None, "paid leave", vec![]),
        (None, "email", vec![]),
        (None, "OpenAI", vec![]),
        (None, "AIOps", vec![]),
        (None, "We launch in spring.", vec![]),
        (None, "go the extra mile", vec![]),
        (
            Some("AI Engineer"),
            "Build internal tools.",
            vec![("Artificial Intelligence", Intent::Mention)],
        ),
    ];

    for (title, description, expected) in cases {
        let job = knowledge_job(title, Some(description));
        let classified = classify(&catalog, &job, &[]);
        let anchored = classify_anchors(&catalog, &job, &[]);
        assert_eq!(classified, anchored, "{description}");
        for findings in [&classified, &anchored] {
            let actual: Vec<(&str, Intent)> = findings
                .iter()
                .map(|finding| (finding.term.as_str(), finding.intent))
                .collect();
            assert_eq!(actual, expected, "{description}");
            for finding in findings.iter() {
                for passage in &finding.passages {
                    let text = match passage.field {
                        Field::Title => title.unwrap_or_default(),
                        Field::Description => description,
                    };
                    assert_eq!(
                        text.get(passage.span.clone()),
                        Some(passage.excerpt.as_str()),
                        "{description}"
                    );
                }
            }
        }

        let findings = classify(&catalog, &job, &[]);
        match description {
            "AI and Artificial Intelligence required." => {
                let ai = finding(&findings, "Artificial Intelligence").unwrap();
                assert_eq!(ai.intent, Intent::Required);
                assert_eq!(ai.passages.len(), 1);
                let p = &ai.passages[0];
                let text = description;
                assert_eq!(text.get(p.span.clone()), Some(p.excerpt.as_str()));
            }
            "Required: AI or Python" => {
                let ai = finding(&findings, "Artificial Intelligence").unwrap();
                let python = finding(&findings, "Python").unwrap();
                assert_eq!(ai.intent, Intent::Alternative);
                assert_eq!(python.intent, Intent::Alternative);
                let group = ai.passages[0].group.clone().expect("shared alternative group");
                assert_eq!(python.passages[0].group.as_ref(), Some(&group));
                assert_eq!(&description[group], "AI or Python");
            }
            "AI Engineer" => {}
            _ => {}
        }
        if title == Some("AI Engineer") {
            let ai = finding(&findings, "Artificial Intelligence").unwrap();
            assert_eq!(ai.passages.len(), 1);
            assert_eq!(ai.passages[0].field, Field::Title);
            assert_eq!(ai.passages[0].excerpt, "AI Engineer");
            assert!(ai.passages.iter().all(|passage| passage.field != Field::Description));
        }
    }

    let plus_job = knowledge_job(None, Some("AI is a plus."));
    let conflict = [Observation {
        term: "AI".into(),
        category: "Other".into(),
        intent: Intent::Required,
        evidence: "AI is a plus.".into(),
    }];
    let findings = classify(&catalog, &plus_job, &conflict);
    assert_eq!(
        finding(&findings, "Artificial Intelligence").unwrap().intent,
        Intent::Review
    );

    let no_ai_job = knowledge_job(None, Some("No AI experience required."));
    let no_ai_hint = [Observation {
        term: "AI".into(),
        category: "Other".into(),
        intent: Intent::Required,
        evidence: "No AI experience required.".into(),
    }];
    let findings = classify(&catalog, &no_ai_job, &no_ai_hint);
    assert_eq!(
        finding(&findings, "Artificial Intelligence").unwrap().intent,
        Intent::Excluded
    );
    let anchored = classify_anchors(&catalog, &no_ai_job, &no_ai_hint);
    assert_eq!(
        finding(&anchored, "Artificial Intelligence").unwrap().intent,
        Intent::Excluded
    );
    Ok(())
}

fn finding_snapshot(catalog: &Catalog, jobs: &[JobPayload], names: &HashMap<String, i64>) -> Vec<FindingRow> {
    let mut rows = Vec::new();
    for job in jobs {
        let text = job.description.as_deref().unwrap_or_default();
        for finding in classify(catalog, job, &[]) {
            let Some(&id) = names.get(&finding.term) else {
                continue;
            };
            for passage in &finding.passages {
                let field = match passage.field {
                    Field::Title => "title",
                    Field::Description => "description",
                };
                rows.push((
                    id,
                    finding.intent.as_str(),
                    field.to_string(),
                    passage.version.clone(),
                    passage.span.start,
                    passage.span.end,
                    text.get(passage.span.clone()).unwrap_or_default().to_string(),
                ));
            }
        }
    }
    rows.sort();
    rows
}

fn mention_snapshot(catalog: &Catalog, jobs: &[JobPayload]) -> Vec<(i64, &'static str, usize, usize, Option<String>)> {
    let mut rows = Vec::new();
    for job in jobs {
        for mention in catalog.mentions(job) {
            let field = match mention.field {
                Field::Title => "title",
                Field::Description => "description",
            };
            rows.push((
                mention.topic_id,
                field,
                mention.span.start,
                mention.span.end,
                mention.version.clone(),
            ));
        }
    }
    rows.sort();
    rows
}

#[laravel::test(app = sqlite)]
async fn knowledge_management_spellings(_app: Application) -> laravel::Result<()> {
    let ai = accepted_subject("Artificial Intelligence", "Other", &["Artificial Intelligence", "AI"]).await?;
    let mut stored = KnowledgeTopic::find_or_fail(ai.id).await?;
    update!(stored { case_sensitive: true }).await?;
    accepted_subject("Café", "Other", &["Café"]).await?;
    accepted_subject("Spring", "Frameworks and runtimes", &["Spring"]).await?;
    let spring_boot = accepted_subject("Spring Boot", "Frameworks and runtimes", &["Spring Boot"]).await?;
    let mut stored = KnowledgeTopic::find_or_fail(spring_boot.id).await?;
    update!(stored {
        recognize_versions: true,
        require_review: true,
    })
    .await?;
    accepted_subject("Docker 24", "Infrastructure", &["Docker 24"]).await?;

    let catalog = Catalog::load().await?;
    let cafe_id = catalog.lookup("Café").unwrap().id;
    for text in ["Café required.", "Cafe\u{301} required."] {
        let job = knowledge_job(None, Some(text));
        let findings = classify(&catalog, &job, &[]);
        let cafe = finding(&findings, "Café").expect("accented subject");
        assert_eq!(cafe.intent, Intent::Required);
        let passage = &cafe.passages[0];
        assert_eq!(text.get(passage.span.clone()), Some(passage.excerpt.as_str()));
        let mention = catalog
            .mentions(&job)
            .into_iter()
            .find(|mention| mention.topic_id == cafe_id)
            .expect("accent mention");
        assert_eq!(&text[mention.span.clone()], text.trim_end_matches(" required."));
        assert!(catalog.mentions(&job).len() == 1);
    }

    for text in ["Machine\tLearning required.", "Machine   Learning required."] {
        let findings = classify(&catalog, &knowledge_job(None, Some(text)), &[]);
        assert_eq!(
            finding(&findings, "Machine Learning")
                .expect("horizontal spaces")
                .intent,
            Intent::Required
        );
    }
    let broken = "Machine\nLearning required.";
    assert!(
        finding(
            &classify(&catalog, &knowledge_job(None, Some(broken)), &[]),
            "Machine Learning"
        )
        .is_none()
    );

    let powered = "AI-powered required.";
    let findings = classify(&catalog, &knowledge_job(None, Some(powered)), &[]);
    let ai_finding = finding(&findings, "Artificial Intelligence").expect("AI-powered");
    assert_eq!(ai_finding.intent, Intent::Required);
    let mention = catalog
        .mentions(&knowledge_job(None, Some(powered)))
        .into_iter()
        .find(|mention| mention.topic_id == ai.id)
        .expect("AI mention");
    assert_eq!(&powered[mention.span.clone()], "AI");

    let openai = "OpenAI required.";
    assert!(
        finding(
            &classify(&catalog, &knowledge_job(None, Some(openai)), &[]),
            "Artificial Intelligence"
        )
        .is_none()
    );

    let spring_text = "Spring Boot 3.2 required.";
    let findings = classify(&catalog, &knowledge_job(None, Some(spring_text)), &[]);
    assert!(finding(&findings, "Spring").is_none());
    let boot = finding(&findings, "Spring Boot").expect("Spring Boot");
    let p = &boot.passages[0];
    assert_eq!(p.version.as_deref(), Some("3.2"));
    assert_eq!(p.intent, Intent::Review);
    assert_eq!(spring_text.get(p.span.clone()), Some(p.excerpt.as_str()));
    let spring_only = classify(&catalog, &knowledge_job(None, Some("Spring required.")), &[]);
    assert_eq!(finding(&spring_only, "Spring").unwrap().intent, Intent::Required);

    let punctuation = "C++17, C#, .NET, Node.js, CI/CD required.";
    let mentions = catalog.mentions(&knowledge_job(None, Some(punctuation)));
    let spellings: Vec<(&str, Option<&str>)> = mentions
        .iter()
        .map(|mention| (&punctuation[mention.span.clone()], mention.version.as_deref()))
        .collect();
    assert_eq!(
        spellings,
        [
            ("C++", Some("17")),
            ("C#", None),
            (".NET", None),
            ("Node.js", None),
            ("CI/CD", None),
        ]
    );

    let literal = "Docker 24 required.";
    let findings = classify(&catalog, &knowledge_job(None, Some(literal)), &[]);
    let exact = finding(&findings, "Docker 24").expect("literal name ending in digits");
    assert_eq!(exact.intent, Intent::Required);
    assert_eq!(exact.passages[0].version, None);
    assert!(finding(&findings, "Docker").is_none());
    let versioned = "Docker 25 required.";
    let findings = classify(&catalog, &knowledge_job(None, Some(versioned)), &[]);
    let docker = finding(&findings, "Docker").expect("versioned Docker");
    assert_eq!(docker.passages[0].version.as_deref(), Some("25"));

    for name in ["Docker", "C++"] {
        let mut topic = KnowledgeTopic::find_or_fail(catalog.lookup(name).unwrap().id).await?;
        update!(topic {
            recognize_versions: false
        })
        .await?;
    }
    let no_versions = Catalog::load().await?;
    let findings = classify(&no_versions, &knowledge_job(None, Some("Docker 25 required.")), &[]);
    let docker = finding(&findings, "Docker").expect("plain Docker before a number");
    assert_eq!(docker.intent, Intent::Required);
    assert_eq!(docker.passages[0].version, None);
    let findings = classify(&no_versions, &knowledge_job(None, Some("C++17 required.")), &[]);
    assert!(finding(&findings, "C++").is_none());
    assert!(finding(&findings, "C").is_none());

    let lowercase_job = knowledge_job(None, Some("ai required."));
    let hints = [Observation {
        term: "AI".into(),
        category: "Other".into(),
        intent: Intent::Required,
        evidence: "ai required.".into(),
    }];
    let lowercase_hints = classify(&catalog, &lowercase_job, &hints);
    assert!(finding(&lowercase_hints, "Artificial Intelligence").is_none());
    let lowercase_anchors = classify_anchors(&catalog, &lowercase_job, &hints);
    assert!(finding(&lowercase_anchors, "Artificial Intelligence").is_none());

    let mixed = knowledge_job(None, Some("Required: ai or Python or Go"));
    let findings = classify(&catalog, &mixed, &[]);
    assert!(finding(&findings, "Artificial Intelligence").is_none());
    let python = finding(&findings, "Python").expect("unrelated alternative");
    let go = finding(&findings, "Go").expect("unrelated alternative");
    assert_eq!(python.intent, Intent::Alternative);
    assert_eq!(go.intent, Intent::Alternative);
    assert_eq!(python.passages[0].group, go.passages[0].group);
    assert!(python.passages[0].group.is_some());

    let baseline = Catalog::load().await?;
    let jobs = vec![
        knowledge_job(None, Some("Go 1.22 required.")),
        knowledge_job(None, Some("go the extra mile")),
        knowledge_job(None, Some("Go")),
        knowledge_job(None, Some("Rust 2021 required.")),
        knowledge_job(None, Some("Apply rust prevention treatment to metal components.")),
        knowledge_job(None, Some("Rust")),
        knowledge_job(None, Some("C 11 required.")),
        knowledge_job(None, Some("vitamin C")),
        knowledge_job(None, Some("R 4.3 required.")),
        knowledge_job(None, Some("Mentor junior engineers")),
        knowledge_job(None, Some("Mentoring")),
    ];
    let baseline_names: HashMap<String, i64> = KnowledgeTopic::all()
        .await?
        .into_iter()
        .map(|topic| (topic.name, topic.id))
        .collect();
    let baseline_findings = finding_snapshot(&baseline, &jobs, &baseline_names);
    let baseline_mentions = mention_snapshot(&baseline, &jobs);

    for (name, renamed, category) in [
        ("Go", "Go Systems", "Professional skills"),
        ("Rust", "Rust Systems", "Infrastructure"),
        ("C", "C Systems", "Other"),
        ("R", "R Systems", "Databases"),
        ("Mentoring", "Coaching", "Other"),
    ] {
        let mut topic = KnowledgeTopic::first_where(KnowledgeTopic::name.eq(name))
            .await?
            .unwrap();
        let category_id = category_id(category).await;
        update!(topic {
            name: renamed,
            category_id,
        })
        .await?;
    }
    let renamed = Catalog::load().await?;
    let renamed_names: HashMap<String, i64> = KnowledgeTopic::all()
        .await?
        .into_iter()
        .map(|topic| (topic.name, topic.id))
        .collect();
    assert_eq!(finding_snapshot(&renamed, &jobs, &renamed_names), baseline_findings);
    assert_eq!(mention_snapshot(&renamed, &jobs), baseline_mentions);
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_management_source_categories(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let languages = category_id("Languages").await;
    let other = category_id("Other").await;
    let databases = category_id("Databases").await;
    assert_eq!(catalog.source_category_id("Languages"), languages);
    assert_eq!(catalog.source_category_id("Other"), other);
    assert_eq!(catalog.source_category_id("Unknown"), other);

    let mut row = KnowledgeCategory::find_or_fail(languages).await?;
    let name = "Code".to_string();
    update!(row { name }).await?;
    let renamed_id = category_id("Code").await;
    let fallback = databases;
    db::query!(
        "UPDATE knowledge_catalog_state SET fallback_category_id = {fallback}, revision = revision + 1 WHERE id = 1"
    )
    .update()
    .await?;
    let catalog = Catalog::load().await?;
    assert_eq!(catalog.source_category_id("Languages"), renamed_id);
    assert_eq!(catalog.source_category_id("Other"), databases);
    assert_eq!(catalog.source_category_id("Unknown"), databases);

    let php_job = knowledge_job(None, Some("PHP required."));
    let (pipeline, scan) = evaluated_job(&php_job, "https://example.org/jobs/pending-source-label").await?;
    let php_hint = [Observation {
        term: "PHP".into(),
        category: "Languages".into(),
        intent: Intent::Required,
        evidence: "PHP required.".into(),
    }];
    knowledge_actions::replace(&catalog, &pipeline, &scan, &php_job, Some(&php_hint), true).await?;
    let php = KnowledgeTopic::first_where(KnowledgeTopic::name.eq("PHP"))
        .await?
        .expect("pending PHP");
    assert_eq!(php.status, TopicStatus::Pending);
    assert_eq!(php.category_id, renamed_id);
    assert!(php.recognize_versions);
    assert!(!php.professional);

    let bogus_job = knowledge_job(None, Some("BogusSkill required."));
    let (pipeline, scan) = evaluated_job(&bogus_job, "https://example.org/jobs/pending-fallback").await?;
    let bogus_hint = [Observation {
        term: "BogusSkill".into(),
        category: "Other".into(),
        intent: Intent::Required,
        evidence: "BogusSkill required.".into(),
    }];
    knowledge_actions::replace(&catalog, &pipeline, &scan, &bogus_job, Some(&bogus_hint), true).await?;
    let bogus = KnowledgeTopic::first_where(KnowledgeTopic::name.eq("BogusSkill"))
        .await?
        .expect("pending fallback subject");
    assert_eq!(bogus.category_id, databases);
    assert!(!bogus.recognize_versions);
    assert!(!bogus.professional);
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_management_current_catalog_revision(_app: Application) -> laravel::Result<()> {
    let subject = accepted_subject("Artificial Intelligence", "Other", &["Artificial Intelligence"]).await?;
    let stale = Catalog::load().await?;
    create!(KnowledgeTopicAlias {
        key: "ai",
        topic_id: subject.id,
        spelling: "AI",
    })
    .await?;
    db::query!("UPDATE knowledge_catalog_state SET revision = revision + 1 WHERE id = 1")
        .update()
        .await?;

    let job = knowledge_job(None, Some("AI required."));
    let (pipeline, scan) = evaluated_job(&job, "https://example.org/jobs/stale-catalog-revision").await?;
    knowledge_actions::replace(&stale, &pipeline, &scan, &job, Some(&[]), true).await?;
    let linked = link(&pipeline, subject.id).await?.expect("link from current catalog");
    assert_eq!(linked.join.intent, "required");
    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_management_categories(app: Application) -> laravel::Result<()> {
    async fn revision() -> laravel::Result<i64> {
        Ok(db::query!("SELECT revision FROM knowledge_catalog_state WHERE id = 1")
            .scalar()
            .await?
            .unwrap_or_default())
    }

    let admin = User::factory().admin().create().await?;
    let languages_id = category_id("Languages").await;
    let databases_id = category_id("Databases").await;
    let other_id = category_id("Other").await;

    let page = app
        .get("/admin/knowledge-vault/settings?section=categories")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    assert_eq!(page.page().component.as_str(), "admin/Knowledge/Settings");
    page.has("revision").equals("section", "categories");
    page.equals(
        "categories",
        json!([
            "Languages",
            "Frameworks and runtimes",
            "Databases",
            "Infrastructure",
            "Engineering practices",
            "Professional skills",
            "Other"
        ]),
    );

    assert_eq!(revision().await?, 1);
    app.post("/admin/knowledge-vault/categories")
        .acting_as(&admin)
        .json(json!({"name": "Data and AI", "make_fallback": false, "revision": 1}))
        .await
        .assert_redirect();
    assert_eq!(revision().await?, 2);
    let custom = KnowledgeCategory::first_where(KnowledgeCategory::name.eq("Data and AI"))
        .await?
        .expect("custom category");
    assert_eq!(custom.source_label, None);
    let after_create = app
        .get("/admin/knowledge-vault/settings?section=categories")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    after_create
        .equals("rows.7.name", "Data and AI")
        .equals("rows.7.member_count", 0);

    app.patch(format!("/admin/knowledge-vault/categories/{languages_id}"))
        .acting_as(&admin)
        .json(json!({"name": "Code", "make_fallback": false, "revision": 2}))
        .await
        .assert_redirect();
    assert_eq!(revision().await?, 3);
    let renamed = KnowledgeCategory::find_or_fail(languages_id).await?;
    assert_eq!(renamed.name, "Code");
    assert_eq!(renamed.source_label.as_deref(), Some("Languages"));
    let index_categories = app
        .get("/admin/knowledge-vault")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    index_categories
        .equals("categories.0", "Code")
        .equals("categories.7", "Data and AI");
    let suggestion_categories = app
        .get("/admin/knowledge-vault/suggestions")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    suggestion_categories
        .equals("categories.0", "Code")
        .equals("categories.7", "Data and AI");

    let catalog = Catalog::load().await?;
    assert_eq!(catalog.source_category_id("Languages"), languages_id);
    let php_job = knowledge_job(None, Some("PHP required."));
    let (php_pipeline, php_scan) = evaluated_job(&php_job, "https://example.org/jobs/managed-category-php").await?;
    let php_hints = [Observation {
        term: "PHP".into(),
        category: "Languages".into(),
        intent: Intent::Required,
        evidence: "PHP required.".into(),
    }];
    knowledge_actions::replace(&catalog, &php_pipeline, &php_scan, &php_job, Some(&php_hints), true).await?;
    let php = KnowledgeTopic::first_where(KnowledgeTopic::name.eq("PHP"))
        .await?
        .expect("pending PHP");
    assert_eq!(php.status, TopicStatus::Pending);
    assert_eq!(php.category_id, languages_id);

    app.patch(format!("/admin/knowledge-vault/suggestions/{}", php.id))
        .acting_as(&admin)
        .json(json!({"action": "accept", "category": "Data and AI"}))
        .await
        .assert_redirect();
    assert_eq!(revision().await?, 4);
    let saved_php = KnowledgeTopic::find_or_fail(php.id).await?;
    assert_eq!(saved_php.status, TopicStatus::Accepted);
    assert_eq!(saved_php.category_id, custom.id);
    let php_show = app
        .get(format!("/admin/knowledge-vault/topics/{}", php.id))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    php_show
        .equals("topic.category", "Data and AI")
        .equals("categories.7", "Data and AI");
    let filtered_by_category = app
        .get("/admin/knowledge-vault?category=Data%20and%20AI")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    filtered_by_category
        .has_count("topics", 1)
        .equals("topics.0.name", "PHP");

    app.patch(format!("/admin/knowledge-vault/suggestions/{}", php.id))
        .acting_as(&admin)
        .json(json!({"action": "accept", "category": "Code"}))
        .await
        .assert_redirect();
    assert_eq!(revision().await?, 4);
    assert_eq!(KnowledgeTopic::find_or_fail(php.id).await?.category_id, custom.id);

    app.post("/admin/knowledge-vault/categories")
        .acting_as(&admin)
        .json(json!({"name": "  data   and ai  ", "make_fallback": false, "revision": 4}))
        .await
        .assert_status(422)
        .assert_invalid(&["name"]);
    app.post("/admin/knowledge-vault/categories")
        .acting_as(&admin)
        .json(json!({"name": "x".repeat(65), "make_fallback": false, "revision": 4}))
        .await
        .assert_status(422)
        .assert_invalid(&["name"]);
    app.post("/admin/knowledge-vault/categories")
        .acting_as(&admin)
        .json(json!({"name": "Stale", "make_fallback": false, "revision": 3}))
        .await
        .assert_status(422)
        .assert_invalid(&["revision"]);
    assert!(
        KnowledgeCategory::first_where(KnowledgeCategory::name.eq("Stale"))
            .await?
            .is_none()
    );

    app.delete(format!("/admin/knowledge-vault/categories/{}", custom.id))
        .acting_as(&admin)
        .json(json!({"destination_id": other_id, "revision": 4, "confirmed": false}))
        .await
        .assert_status(422)
        .assert_invalid(&["confirmed"]);
    app.delete(format!("/admin/knowledge-vault/categories/{}", custom.id))
        .acting_as(&admin)
        .json(json!({"destination_id": null, "revision": 4, "confirmed": true}))
        .await
        .assert_status(422)
        .assert_invalid(&["destination_id"]);
    app.delete(format!("/admin/knowledge-vault/categories/{}", custom.id))
        .acting_as(&admin)
        .json(json!({"destination_id": custom.id, "revision": 4, "confirmed": true}))
        .await
        .assert_status(422)
        .assert_invalid(&["destination_id"]);
    app.delete(format!("/admin/knowledge-vault/categories/{other_id}"))
        .acting_as(&admin)
        .json(json!({"destination_id": custom.id, "revision": 4, "confirmed": true}))
        .await
        .assert_status(422)
        .assert_invalid(&["fallback"]);
    assert_eq!(revision().await?, 4);
    assert_eq!(KnowledgeTopic::find_or_fail(php.id).await?.category_id, custom.id);
    assert!(KnowledgeCategory::find(other_id).await?.is_some());

    app.patch(format!("/admin/knowledge-vault/categories/{databases_id}"))
        .acting_as(&admin)
        .json(json!({"name": "Databases", "make_fallback": true, "revision": 4}))
        .await
        .assert_redirect();
    assert_eq!(revision().await?, 5);
    let fallback: i64 = db::query!("SELECT fallback_category_id FROM knowledge_catalog_state WHERE id = 1")
        .scalar()
        .await?
        .expect("fallback category");
    assert_eq!(fallback, databases_id);
    app.patch(format!("/admin/knowledge-vault/categories/{databases_id}"))
        .acting_as(&admin)
        .json(json!({"name": "Storage", "make_fallback": false, "revision": 5}))
        .await
        .assert_redirect();
    assert_eq!(revision().await?, 6);
    let fallback_row = KnowledgeCategory::find_or_fail(databases_id).await?;
    assert_eq!(fallback_row.name, "Storage");
    assert_eq!(fallback_row.source_label.as_deref(), Some("Databases"));
    let fallback_after_rename: i64 =
        db::query!("SELECT fallback_category_id FROM knowledge_catalog_state WHERE id = 1")
            .scalar()
            .await?
            .expect("fallback category");
    assert_eq!(fallback_after_rename, databases_id);

    let member_ids_before: Vec<i64> = KnowledgeTopic::query()
        .filter(KnowledgeTopic::category_id.eq(languages_id))
        .order_by(KnowledgeTopic::id.asc())
        .pluck(KnowledgeTopic::id)
        .await?;
    assert!(!member_ids_before.is_empty());
    app.delete(format!("/admin/knowledge-vault/categories/{languages_id}"))
        .acting_as(&admin)
        .json(json!({"destination_id": custom.id, "revision": 6, "confirmed": true}))
        .await
        .assert_redirect();
    assert_eq!(revision().await?, 7);
    assert!(KnowledgeCategory::find(languages_id).await?.is_none());
    let custom_members: Vec<i64> = KnowledgeTopic::query()
        .filter(KnowledgeTopic::category_id.eq(custom.id))
        .order_by(KnowledgeTopic::id.asc())
        .pluck(KnowledgeTopic::id)
        .await?;
    for id in &member_ids_before {
        assert!(custom_members.contains(id), "subject {id} must survive reassignment");
    }
    assert_eq!(custom_members.len(), member_ids_before.len() + 1);

    app.post("/admin/knowledge-vault/categories")
        .acting_as(&admin)
        .json(json!({"name": "Languages", "make_fallback": false, "revision": 7}))
        .await
        .assert_redirect();
    assert_eq!(revision().await?, 8);
    let new_languages = KnowledgeCategory::first_where(KnowledgeCategory::name.eq("Languages"))
        .await?
        .expect("new Languages category");
    assert_ne!(new_languages.id, languages_id);
    assert_eq!(new_languages.source_label, None);
    let catalog = Catalog::load().await?;
    assert_eq!(catalog.source_category_id("Languages"), fallback);

    let kotlin_job = knowledge_job(None, Some("Kotlin required."));
    let (kotlin_pipeline, kotlin_scan) =
        evaluated_job(&kotlin_job, "https://example.org/jobs/managed-category-kotlin").await?;
    let kotlin_hints = [Observation {
        term: "Kotlin".into(),
        category: "Other".into(),
        intent: Intent::Required,
        evidence: "Kotlin required.".into(),
    }];
    knowledge_actions::replace(
        &catalog,
        &kotlin_pipeline,
        &kotlin_scan,
        &kotlin_job,
        Some(&kotlin_hints),
        true,
    )
    .await?;
    let kotlin = KnowledgeTopic::first_where(KnowledgeTopic::name.eq("Kotlin"))
        .await?
        .expect("pending Kotlin");
    assert_eq!(kotlin.category_id, fallback);

    let unknown_job = knowledge_job(None, Some("MysteryTool required."));
    let (unknown_pipeline, unknown_scan) =
        evaluated_job(&unknown_job, "https://example.org/jobs/managed-category-unknown").await?;
    let unknown_hints = [Observation {
        term: "MysteryTool".into(),
        category: "Unknown Provider Label".into(),
        intent: Intent::Required,
        evidence: "MysteryTool required.".into(),
    }];
    knowledge_actions::replace(
        &catalog,
        &unknown_pipeline,
        &unknown_scan,
        &unknown_job,
        Some(&unknown_hints),
        true,
    )
    .await?;
    let unknown = KnowledgeTopic::first_where(KnowledgeTopic::name.eq("MysteryTool"))
        .await?
        .expect("pending unknown provider category");
    assert_eq!(unknown.category_id, fallback);

    app.post("/admin/knowledge-vault/categories")
        .acting_as(&admin)
        .json(json!({"name": "Temporary", "make_fallback": false, "revision": 8}))
        .await
        .assert_redirect();
    let temporary = KnowledgeCategory::first_where(KnowledgeCategory::name.eq("Temporary"))
        .await?
        .expect("temporary category");
    app.post("/admin/knowledge-vault/categories")
        .acting_as(&admin)
        .json(json!({"name": "Destination", "make_fallback": false, "revision": 9}))
        .await
        .assert_redirect();
    let destination = KnowledgeCategory::first_where(KnowledgeCategory::name.eq("Destination"))
        .await?
        .expect("destination category");

    let accepted = create!(KnowledgeTopic {
        name: "Accepted Member",
        category_id: temporary.id,
        status: TopicStatus::Accepted,
    })
    .await?;
    let pending = create!(KnowledgeTopic {
        name: "Pending Member",
        category_id: temporary.id,
        status: TopicStatus::Pending,
    })
    .await?;
    let dismissed = create!(KnowledgeTopic {
        name: "Dismissed Member",
        category_id: temporary.id,
        status: TopicStatus::Dismissed,
    })
    .await?;
    let archived = create!(KnowledgeTopic {
        name: "Archived Member",
        category_id: temporary.id,
        status: TopicStatus::Accepted,
        archived_at: Some(laravel::now()),
    })
    .await?;
    let member_ids_before: Vec<i64> = KnowledgeTopic::query()
        .filter(KnowledgeTopic::category_id.eq(temporary.id))
        .order_by(KnowledgeTopic::id.asc())
        .pluck(KnowledgeTopic::id)
        .await?;
    app.delete(format!("/admin/knowledge-vault/categories/{}", temporary.id))
        .acting_as(&admin)
        .json(json!({"destination_id": destination.id, "revision": 10, "confirmed": true}))
        .await
        .assert_redirect();
    assert_eq!(revision().await?, 11);
    let member_ids_after: Vec<i64> = KnowledgeTopic::query()
        .filter(KnowledgeTopic::category_id.eq(destination.id))
        .order_by(KnowledgeTopic::id.asc())
        .pluck(KnowledgeTopic::id)
        .await?;
    assert_eq!(member_ids_after, member_ids_before);
    for (id, status) in [
        (accepted.id, TopicStatus::Accepted),
        (pending.id, TopicStatus::Pending),
        (dismissed.id, TopicStatus::Dismissed),
        (archived.id, TopicStatus::Accepted),
    ] {
        let saved = KnowledgeTopic::find_or_fail(id).await?;
        assert_eq!(saved.status, status);
        assert_eq!(saved.category_id, destination.id);
    }
    assert!(KnowledgeTopic::find_or_fail(archived.id).await?.archived_at.is_some());

    app.post("/admin/knowledge-vault/categories")
        .acting_as(&admin)
        .json(json!({"name": "Rollback", "make_fallback": false, "revision": 11}))
        .await
        .assert_redirect();
    let rollback_category = KnowledgeCategory::first_where(KnowledgeCategory::name.eq("Rollback"))
        .await?
        .expect("rollback category");
    let rollback_member = create!(KnowledgeTopic {
        name: "Rollback Member",
        category_id: rollback_category.id,
        status: TopicStatus::Accepted,
    })
    .await?;
    db::query!(
        "CREATE TRIGGER fail_category_move BEFORE UPDATE OF category_id ON knowledge_topics BEGIN SELECT RAISE(ABORT, 'move failed'); END"
    )
    .statement()
    .await?;
    let before = (
        KnowledgeCategory::find(rollback_category.id).await?.map(|row| row.name),
        KnowledgeTopic::find_or_fail(rollback_member.id).await?.category_id,
        revision().await?,
    );
    app.delete(format!("/admin/knowledge-vault/categories/{}", rollback_category.id))
        .acting_as(&admin)
        .json(json!({"destination_id": destination.id, "revision": 12, "confirmed": true}))
        .await
        .assert_server_error();
    let after = (
        KnowledgeCategory::find(rollback_category.id).await?.map(|row| row.name),
        KnowledgeTopic::find_or_fail(rollback_member.id).await?.category_id,
        revision().await?,
    );
    assert_eq!(after, before);
    db::query!("DROP TRIGGER fail_category_move").statement().await?;

    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_management_subjects(app: Application) -> laravel::Result<()> {
    async fn revision() -> laravel::Result<i64> {
        Ok(db::query!("SELECT revision FROM knowledge_catalog_state WHERE id = 1")
            .scalar()
            .await?
            .unwrap_or_default())
    }
    async fn alias_owner(alias_key: &str) -> laravel::Result<Vec<i64>> {
        KnowledgeTopicAlias::query()
            .filter(KnowledgeTopicAlias::key.eq(alias_key))
            .order_by(KnowledgeTopicAlias::id.asc())
            .pluck(KnowledgeTopicAlias::topic_id)
            .await
    }

    let admin = User::factory().admin().create().await?;
    let other_id = category_id("Other").await;
    let languages_id = category_id("Languages").await;

    let page = app
        .get("/admin/knowledge-vault/settings?section=subjects")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    assert_eq!(page.page().component.as_str(), "admin/Knowledge/Settings");
    page.has("revision").equals("section", "subjects");

    let rev = revision().await?;
    app.post("/admin/knowledge-vault/subjects")
        .acting_as(&admin)
        .json(json!({
            "name": "  Artificial Intelligence  ",
            "category_id": other_id,
            "aliases": [" AI "],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": rev,
        }))
        .await
        .assert_redirect();
    assert_eq!(revision().await?, rev + 1);
    let topic = KnowledgeTopic::first_where(KnowledgeTopic::name.eq("Artificial Intelligence"))
        .await?
        .expect("created subject");
    let id = topic.id;
    assert_eq!(topic.status, TopicStatus::Accepted);
    assert_eq!(topic.category_id, other_id);
    assert!(!topic.recognize_versions);
    assert!(!topic.case_sensitive);
    assert!(!topic.require_review);
    assert!(!topic.professional);
    assert_eq!(topic.seed_key, None);
    let aliases = KnowledgeTopicAlias::query()
        .filter(KnowledgeTopicAlias::topic_id.eq(id))
        .order_by(KnowledgeTopicAlias::id.asc())
        .get()
        .await?;
    assert_eq!(aliases.len(), 2);
    let canonical_id = aliases
        .iter()
        .find(|alias| alias.key == "artificial intelligence")
        .unwrap()
        .id;
    let ai_alias_id = aliases.iter().find(|alias| alias.key == "ai").unwrap().id;
    assert_eq!(aliases.iter().find(|alias| alias.key == "ai").unwrap().spelling, "AI");
    let catalog = Catalog::load().await?;
    assert_eq!(catalog.lookup("AI").unwrap().id, id);
    assert_eq!(catalog.lookup(" artificial   intelligence ").unwrap().id, id);

    let job = knowledge_job(Some("AI Engineer"), Some("AI required."));
    let (pipeline, scan) = evaluated_job(&job, "https://example.org/jobs/subject-edit-ai").await?;
    knowledge_actions::replace(&catalog, &pipeline, &scan, &job, Some(&[]), true).await?;
    let chapter = create!(KnowledgeChapter {
        topic_id: id,
        kind: ChapterKind::Lesson,
        objective: "AI fundamentals",
        objective_key: "ai fundamentals",
        state: ChapterState::Failed,
        attempt: 1,
        started_at: None,
        content: None,
        model: None,
        generated_at: None,
        title: Some("AI fundamentals"),
        edited_at: None,
        archived_at: None,
    })
    .await?;
    let links_before: Vec<(i64, String, Option<String>, String)> = db::table("knowledge_topic_pipeline")
        .select(["pipeline_id", "intent", "decision", "passages"])
        .filter(db::col("topic_id").eq(id))
        .order_by(db::col("pipeline_id").asc())
        .get::<(i64, String, Option<String>, String)>()
        .await?;
    assert_eq!(links_before.len(), 1);
    let chapter_ids_before: Vec<i64> = db::table("knowledge_chapters")
        .select(["id"])
        .filter(db::col("topic_id").eq(id))
        .order_by(db::col("id").asc())
        .pluck(db::col("id"))
        .await?;
    assert_eq!(chapter_ids_before, vec![chapter.id]);

    let rev = revision().await?;
    app.patch(format!("/admin/knowledge-vault/subjects/{id}"))
        .acting_as(&admin)
        .json(json!({
            "name": "Artificial Intelligence Systems",
            "category_id": other_id,
            "aliases": ["AI"],
            "keep_old_name": true,
            "recognize_versions": true,
            "case_sensitive": false,
            "require_review": true,
            "revision": rev,
        }))
        .await
        .assert_redirect();
    assert_eq!(revision().await?, rev + 1);
    let renamed = KnowledgeTopic::find_or_fail(id).await?;
    assert_eq!(renamed.name, "Artificial Intelligence Systems");
    assert!(renamed.recognize_versions);
    assert!(renamed.require_review);
    assert!(!renamed.case_sensitive);
    assert!(!renamed.professional);
    assert_eq!(renamed.seed_key, None);
    let aliases = KnowledgeTopicAlias::query()
        .filter(KnowledgeTopicAlias::topic_id.eq(id))
        .order_by(KnowledgeTopicAlias::id.asc())
        .get()
        .await?;
    assert!(aliases.iter().any(|alias| alias.key == "ai" && alias.id == ai_alias_id));
    assert!(
        aliases
            .iter()
            .any(|alias| alias.key == "artificial intelligence" && alias.id == canonical_id)
    );
    let catalog = Catalog::load().await?;
    assert_eq!(catalog.lookup("AI").unwrap().id, id);
    assert_eq!(catalog.lookup("Artificial Intelligence").unwrap().id, id);
    assert_eq!(catalog.lookup("Artificial Intelligence Systems").unwrap().id, id);

    let rev = revision().await?;
    app.patch(format!("/admin/knowledge-vault/subjects/{id}"))
        .acting_as(&admin)
        .json(json!({
            "name": "Artificial Intelligence Systems",
            "category_id": languages_id,
            "aliases": ["AI", "Artificial Intelligence"],
            "keep_old_name": true,
            "recognize_versions": true,
            "case_sensitive": false,
            "require_review": true,
            "revision": rev,
        }))
        .await
        .assert_redirect();
    assert_eq!(revision().await?, rev + 1);
    let moved = KnowledgeTopic::find_or_fail(id).await?;
    assert_eq!(moved.category_id, languages_id);
    assert!(moved.recognize_versions);
    assert!(moved.require_review);

    let rev = revision().await?;
    app.patch(format!("/admin/knowledge-vault/subjects/{id}"))
        .acting_as(&admin)
        .json(json!({
            "name": "Artificial Intelligence Systems",
            "category_id": languages_id,
            "aliases": ["AI"],
            "keep_old_name": true,
            "recognize_versions": true,
            "case_sensitive": false,
            "require_review": true,
            "revision": rev,
        }))
        .await
        .assert_redirect();
    assert_eq!(revision().await?, rev + 1);
    let catalog = Catalog::load().await?;
    assert_eq!(catalog.lookup("AI").unwrap().id, id);
    assert!(catalog.lookup("Artificial Intelligence").is_none());
    assert_eq!(alias_owner("artificial intelligence").await?, Vec::<i64>::new());

    let rev = revision().await?;
    app.patch(format!("/admin/knowledge-vault/subjects/{id}"))
        .acting_as(&admin)
        .json(json!({
            "name": "AI",
            "category_id": languages_id,
            "aliases": [],
            "keep_old_name": true,
            "recognize_versions": true,
            "case_sensitive": false,
            "require_review": true,
            "revision": rev,
        }))
        .await
        .assert_redirect();
    assert_eq!(revision().await?, rev + 1);
    let promoted = KnowledgeTopic::find_or_fail(id).await?;
    assert_eq!(promoted.name, "AI");
    let aliases = KnowledgeTopicAlias::query()
        .filter(KnowledgeTopicAlias::topic_id.eq(id))
        .order_by(KnowledgeTopicAlias::id.asc())
        .get()
        .await?;
    assert!(aliases.iter().any(|alias| alias.key == "ai" && alias.id == ai_alias_id));
    let catalog = Catalog::load().await?;
    assert_eq!(catalog.lookup("AI").unwrap().id, id);
    assert_eq!(catalog.lookup("Artificial Intelligence Systems").unwrap().id, id);
    assert!(catalog.lookup("Artificial Intelligence").is_none());

    let rev = revision().await?;
    app.patch(format!("/admin/knowledge-vault/subjects/{id}"))
        .acting_as(&admin)
        .json(json!({
            "name": "Ai",
            "category_id": languages_id,
            "aliases": ["Artificial Intelligence Systems"],
            "keep_old_name": false,
            "recognize_versions": true,
            "case_sensitive": false,
            "require_review": true,
            "revision": rev,
        }))
        .await
        .assert_redirect();
    assert_eq!(revision().await?, rev + 1);
    let case_renamed = KnowledgeTopic::find_or_fail(id).await?;
    assert_eq!(case_renamed.name, "Ai");
    let aliases = KnowledgeTopicAlias::query()
        .filter(KnowledgeTopicAlias::topic_id.eq(id))
        .order_by(KnowledgeTopicAlias::id.asc())
        .get()
        .await?;
    let canonical = aliases.iter().find(|alias| alias.key == "ai").expect("canonical alias");
    assert_eq!(canonical.id, ai_alias_id);
    assert_eq!(canonical.spelling, "Ai");
    let catalog = Catalog::load().await?;
    assert_eq!(catalog.lookup("AI").unwrap().id, id);
    assert_eq!(catalog.lookup("Ai").unwrap().id, id);

    let links_after: Vec<(i64, String, Option<String>, String)> = db::table("knowledge_topic_pipeline")
        .select(["pipeline_id", "intent", "decision", "passages"])
        .filter(db::col("topic_id").eq(id))
        .order_by(db::col("pipeline_id").asc())
        .get::<(i64, String, Option<String>, String)>()
        .await?;
    let chapter_ids_after: Vec<i64> = db::table("knowledge_chapters")
        .select(["id"])
        .filter(db::col("topic_id").eq(id))
        .order_by(db::col("id").asc())
        .pluck(db::col("id"))
        .await?;
    assert_eq!(links_after, links_before);
    assert_eq!(chapter_ids_after, chapter_ids_before);

    let stale_rev = revision().await?;
    app.patch(format!("/admin/knowledge-vault/subjects/{id}"))
        .acting_as(&admin)
        .json(json!({
            "name": "Stale Rename",
            "category_id": languages_id,
            "aliases": ["Artificial Intelligence Systems"],
            "keep_old_name": false,
            "recognize_versions": true,
            "case_sensitive": false,
            "require_review": true,
            "revision": stale_rev - 1,
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["revision"]);
    assert_eq!(KnowledgeTopic::find_or_fail(id).await?.name, "Ai");
    assert_eq!(revision().await?, stale_rev);

    // Built-in identity and the hidden professional flag survive an edit.
    let mentoring = Catalog::load().await?.lookup("Mentoring").unwrap().clone();
    let mentoring_aliases: Vec<String> = KnowledgeTopicAlias::query()
        .filter(KnowledgeTopicAlias::topic_id.eq(mentoring.id))
        .order_by(KnowledgeTopicAlias::id.asc())
        .get()
        .await?
        .into_iter()
        .filter(|alias| alias.key != key("Mentoring"))
        .map(|alias| alias.spelling)
        .collect();
    let rev = revision().await?;
    app.patch(format!("/admin/knowledge-vault/subjects/{}", mentoring.id))
        .acting_as(&admin)
        .json(json!({
            "name": "Coaching",
            "category_id": mentoring.category_id,
            "aliases": mentoring_aliases,
            "keep_old_name": true,
            "recognize_versions": mentoring.recognize_versions,
            "case_sensitive": mentoring.case_sensitive,
            "require_review": mentoring.require_review,
            "revision": rev,
        }))
        .await
        .assert_redirect();
    let coaching = KnowledgeTopic::find_or_fail(mentoring.id).await?;
    assert_eq!(coaching.name, "Coaching");
    assert_eq!(coaching.seed_key.as_deref(), Some("mentoring"));
    assert!(coaching.professional);
    let catalog = Catalog::load().await?;
    assert_eq!(catalog.lookup("Coaching").unwrap().id, mentoring.id);
    assert_eq!(catalog.lookup("Mentoring").unwrap().id, mentoring.id);

    // Opting out releases the previous spelling for later reuse.
    let rev = revision().await?;
    app.post("/admin/knowledge-vault/subjects")
        .acting_as(&admin)
        .json(json!({
            "name": "  Deep Learning  ",
            "category_id": other_id,
            "aliases": ["DL"],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": rev,
        }))
        .await
        .assert_redirect();
    let ml = KnowledgeTopic::first_where(KnowledgeTopic::name.eq("Deep Learning"))
        .await?
        .expect("machine learning subject");
    assert_eq!(ml.name, "Deep Learning");
    let rev = revision().await?;
    app.patch(format!("/admin/knowledge-vault/subjects/{}", ml.id))
        .acting_as(&admin)
        .json(json!({
            "name": "DL Ops",
            "category_id": other_id,
            "aliases": [],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": rev,
        }))
        .await
        .assert_redirect();
    let catalog = Catalog::load().await?;
    assert_eq!(catalog.lookup("DL Ops").unwrap().id, ml.id);
    assert!(catalog.lookup("Deep Learning").is_none());
    assert!(catalog.lookup("DL").is_none());
    assert_eq!(alias_owner("deep learning").await?, Vec::<i64>::new());
    let rev = revision().await?;
    app.post("/admin/knowledge-vault/subjects")
        .acting_as(&admin)
        .json(json!({
            "name": "Deep Learning",
            "category_id": other_id,
            "aliases": [],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": rev,
        }))
        .await
        .assert_redirect();
    let released = KnowledgeTopic::first_where(KnowledgeTopic::name.eq("Deep Learning"))
        .await?
        .expect("released spelling reused");
    assert_ne!(released.id, ml.id);

    let rev = revision().await?;
    app.post("/admin/knowledge-vault/subjects")
        .acting_as(&admin)
        .json(json!({
            "name": "Implicit Canonical",
            "category_id": other_id,
            "aliases": ["Implicit Canonical"],
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": rev,
        }))
        .await
        .assert_redirect();
    let implicit = KnowledgeTopic::first_where(KnowledgeTopic::name.eq("Implicit Canonical"))
        .await?
        .expect("implicit canonical subject");
    assert_eq!(alias_owner("implicit canonical").await?, vec![implicit.id]);
    let rev = revision().await?;
    app.patch(format!("/admin/knowledge-vault/subjects/{}", implicit.id))
        .acting_as(&admin)
        .json(json!({
            "name": "Implicit Renamed",
            "category_id": other_id,
            "aliases": [],
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": rev,
        }))
        .await
        .assert_redirect();
    let catalog = Catalog::load().await?;
    assert_eq!(catalog.lookup("Implicit Renamed").unwrap().id, implicit.id);
    assert_eq!(catalog.lookup("Implicit Canonical").unwrap().id, implicit.id);

    // Lengths, whitespace, duplicate explicit aliases and unsupported spellings.
    let rev = revision().await?;
    let long_name = "x".repeat(97);
    app.post("/admin/knowledge-vault/subjects")
        .acting_as(&admin)
        .json(json!({
            "name": long_name,
            "category_id": other_id,
            "aliases": [],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": rev,
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["name"]);
    let long_alias = "y".repeat(97);
    app.post("/admin/knowledge-vault/subjects")
        .acting_as(&admin)
        .json(json!({
            "name": "Long Alias Subject",
            "category_id": other_id,
            "aliases": [long_alias],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": rev,
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["aliases"]);
    app.post("/admin/knowledge-vault/subjects")
        .acting_as(&admin)
        .json(json!({
            "name": "Bad Spelling",
            "category_id": other_id,
            "aliases": ["AI-powered"],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": rev,
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["aliases"]);
    app.post("/admin/knowledge-vault/subjects")
        .acting_as(&admin)
        .json(json!({
            "name": "C--",
            "category_id": other_id,
            "aliases": [],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": rev,
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["name"]);
    app.post("/admin/knowledge-vault/subjects")
        .acting_as(&admin)
        .json(json!({
            "name": "Duplicate Aliases",
            "category_id": other_id,
            "aliases": ["Dup Term", " dup   term "],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": rev,
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["aliases"]);
    app.post("/admin/knowledge-vault/subjects")
        .acting_as(&admin)
        .json(json!({
            "name": "Blank Alias",
            "category_id": other_id,
            "aliases": ["   "],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": rev,
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["aliases"]);
    assert_eq!(revision().await?, rev);
    let ninety_six = "z".repeat(96);
    app.post("/admin/knowledge-vault/subjects")
        .acting_as(&admin)
        .json(json!({
            "name": "Punctuation Subject",
            "category_id": other_id,
            "aliases": ["X++", "X#", "X/Y", ninety_six],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": rev,
        }))
        .await
        .assert_redirect();
    assert_eq!(revision().await?, rev + 1);
    let punctuation = KnowledgeTopic::first_where(KnowledgeTopic::name.eq("Punctuation Subject"))
        .await?
        .expect("punctuation subject");
    for alias in ["x++", "x#", "x/y", &ninety_six] {
        assert_eq!(alias_owner(alias).await?, vec![punctuation.id]);
    }

    // One global alias owner across accepted, pending, dismissed, archived and
    // case-sensitive subjects.
    let pending = create!(KnowledgeTopic {
        name: "Pending Claim",
        category_id: other_id,
        status: TopicStatus::Pending,
    })
    .await?;
    create!(KnowledgeTopicAlias {
        key: "pending claim",
        topic_id: pending.id,
        spelling: "Pending Claim",
    })
    .await?;
    create!(KnowledgeTopicAlias {
        key: "pending alias",
        topic_id: pending.id,
        spelling: "Pending Alias",
    })
    .await?;
    let dismissed = create!(KnowledgeTopic {
        name: "Dismissed Claim",
        category_id: other_id,
        status: TopicStatus::Dismissed,
    })
    .await?;
    create!(KnowledgeTopicAlias {
        key: "dismissed claim",
        topic_id: dismissed.id,
        spelling: "Dismissed Claim",
    })
    .await?;
    let archived = create!(KnowledgeTopic {
        name: "Archived Claim",
        category_id: other_id,
        status: TopicStatus::Accepted,
        archived_at: Some(laravel::now()),
    })
    .await?;
    create!(KnowledgeTopicAlias {
        key: "archived claim",
        topic_id: archived.id,
        spelling: "Archived Claim",
    })
    .await?;
    create!(KnowledgeTopicAlias {
        key: "archived alias",
        topic_id: archived.id,
        spelling: "Archived Alias",
    })
    .await?;
    let active = create!(KnowledgeTopic {
        name: "Active Owner",
        category_id: other_id,
        status: TopicStatus::Accepted,
    })
    .await?;
    create!(KnowledgeTopicAlias {
        key: "active owner",
        topic_id: active.id,
        spelling: "Active Owner",
    })
    .await?;
    create!(KnowledgeTopicAlias {
        key: "active alias",
        topic_id: active.id,
        spelling: "Active Alias",
    })
    .await?;
    let case_owner = create!(KnowledgeTopic {
        name: "Case Owner",
        category_id: other_id,
        status: TopicStatus::Accepted,
        case_sensitive: true,
    })
    .await?;
    create!(KnowledgeTopicAlias {
        key: "case owner",
        topic_id: case_owner.id,
        spelling: "Case Owner",
    })
    .await?;
    create!(KnowledgeTopicAlias {
        key: "case reserved",
        topic_id: case_owner.id,
        spelling: "Case Reserved",
    })
    .await?;

    let rev = revision().await?;
    let pending_conflict = app
        .post("/admin/knowledge-vault/subjects")
        .acting_as(&admin)
        .json(json!({
            "name": "Pending Collision",
            "category_id": other_id,
            "aliases": ["pending alias"],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": rev,
        }))
        .await;
    pending_conflict.assert_status(422).assert_invalid(&["aliases"]);
    assert!(pending_conflict.text().contains("Pending Claim"));
    assert!(pending_conflict.text().contains("Review"));
    let pending_body = pending_conflict.json();
    assert_eq!(pending_body["conflict"]["field"], json!("aliases"));
    assert_eq!(
        pending_body["conflict"]["owner"],
        json!({
            "id": pending.id,
            "name": "Pending Claim",
            "state": "pending",
            "action": "review"
        })
    );
    let dismissed_conflict = app
        .post("/admin/knowledge-vault/subjects")
        .acting_as(&admin)
        .json(json!({
            "name": "Dismissed Claim",
            "category_id": other_id,
            "aliases": [],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": rev,
        }))
        .await;
    dismissed_conflict.assert_status(422).assert_invalid(&["name"]);
    assert!(dismissed_conflict.text().contains("Dismissed Claim"));
    assert!(dismissed_conflict.text().contains("Reclaim"));
    let dismissed_body = dismissed_conflict.json();
    assert_eq!(dismissed_body["conflict"]["field"], json!("name"));
    assert_eq!(
        dismissed_body["conflict"]["owner"],
        json!({
            "id": dismissed.id,
            "name": "Dismissed Claim",
            "state": "dismissed",
            "action": "reclaim"
        })
    );
    let archived_conflict = app
        .post("/admin/knowledge-vault/subjects")
        .acting_as(&admin)
        .json(json!({
            "name": "Archived Collision",
            "category_id": other_id,
            "aliases": ["archived alias"],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": rev,
        }))
        .await;
    archived_conflict.assert_status(422).assert_invalid(&["aliases"]);
    assert!(archived_conflict.text().contains("Archived Claim"));
    assert!(archived_conflict.text().contains("Restore"));
    let archived_body = archived_conflict.json();
    assert_eq!(archived_body["conflict"]["field"], json!("aliases"));
    assert_eq!(
        archived_body["conflict"]["owner"],
        json!({
            "id": archived.id,
            "name": "Archived Claim",
            "state": "archived",
            "action": "restore"
        })
    );
    let active_conflict = app
        .post("/admin/knowledge-vault/subjects")
        .acting_as(&admin)
        .json(json!({
            "name": "Active Collision",
            "category_id": other_id,
            "aliases": ["active alias"],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": rev,
        }))
        .await;
    active_conflict.assert_status(422).assert_invalid(&["aliases"]);
    assert!(active_conflict.text().contains("Active Owner"));
    assert!(active_conflict.text().contains("Edit"));
    let active_body = active_conflict.json();
    assert_eq!(active_body["conflict"]["field"], json!("aliases"));
    assert_eq!(
        active_body["conflict"]["owner"],
        json!({
            "id": active.id,
            "name": "Active Owner",
            "state": "accepted",
            "action": "edit"
        })
    );

    let other_category = other_id.to_string();
    let revision_value = rev.to_string();
    let form_conflict = app
        .post("/admin/knowledge-vault/subjects")
        .acting_as(&admin)
        .from("/admin/knowledge-vault/settings?section=subjects")
        .form([
            ("name", "Archived Claim"),
            ("category_id", other_category.as_str()),
            ("revision", revision_value.as_str()),
        ])
        .await;
    form_conflict.assert_redirect_back_with_errors(&["name"]);
    let flashed_conflict = form_conflict
        .session("knowledge_conflict")
        .expect("conflict metadata flashed for the form redirect");
    assert_eq!(flashed_conflict["field"], json!("name"));
    assert_eq!(
        flashed_conflict["owner"],
        json!({
            "id": archived.id,
            "name": "Archived Claim",
            "state": "archived",
            "action": "restore"
        })
    );
    app.post("/admin/knowledge-vault/subjects")
        .acting_as(&admin)
        .json(json!({
            "name": "Case Collision",
            "category_id": other_id,
            "aliases": ["case reserved"],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": rev,
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["aliases"]);
    assert_eq!(revision().await?, rev);
    assert!(
        KnowledgeTopic::first_where(KnowledgeTopic::name.eq("Pending Collision"))
            .await?
            .is_none()
    );
    assert!(
        KnowledgeTopic::first_where(KnowledgeTopic::name.eq("Archived Collision"))
            .await?
            .is_none()
    );
    assert_eq!(alias_owner("pending alias").await?, vec![pending.id]);
    assert_eq!(alias_owner("archived alias").await?, vec![archived.id]);
    assert_eq!(alias_owner("active alias").await?, vec![active.id]);
    assert_eq!(alias_owner("case reserved").await?, vec![case_owner.id]);

    // A database uniqueness race becomes a field error and rolls back every write.
    db::query!(
        "CREATE TRIGGER simulate_alias_unique BEFORE INSERT ON knowledge_topic_aliases \
         WHEN NEW.key = 'raced alias' \
         BEGIN SELECT RAISE(ABORT, 'UNIQUE constraint failed: knowledge_topic_aliases.key'); END"
    )
    .statement()
    .await?;
    let loser_before = (
        revision().await?,
        KnowledgeTopic::query().count().await?,
        KnowledgeTopicAlias::query().count().await?,
        KnowledgeTopic::find_or_fail(id).await?.name,
        KnowledgeTopicAlias::query()
            .filter(KnowledgeTopicAlias::topic_id.eq(id))
            .pluck(KnowledgeTopicAlias::key)
            .await?,
    );
    app.post("/admin/knowledge-vault/subjects")
        .acting_as(&admin)
        .json(json!({
            "name": "Race Loser",
            "category_id": other_id,
            "aliases": ["Raced Alias"],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": loser_before.0,
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["aliases"]);
    app.patch(format!("/admin/knowledge-vault/subjects/{id}"))
        .acting_as(&admin)
        .json(json!({
            "name": "Raced Rename",
            "category_id": languages_id,
            "aliases": ["Raced Alias"],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": true,
            "require_review": true,
            "revision": loser_before.0,
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["aliases"]);
    let loser_after = (
        revision().await?,
        KnowledgeTopic::query().count().await?,
        KnowledgeTopicAlias::query().count().await?,
        KnowledgeTopic::find_or_fail(id).await?.name,
        KnowledgeTopicAlias::query()
            .filter(KnowledgeTopicAlias::topic_id.eq(id))
            .pluck(KnowledgeTopicAlias::key)
            .await?,
    );
    assert_eq!(loser_after, loser_before);
    db::query!("DROP TRIGGER simulate_alias_unique").statement().await?;

    // Concurrent editors claiming one alias leave a single owner and one intact loser.
    let database = FileDatabase::new();
    let first_app = database.app();
    let second_app = database.app();
    let (concurrent_admin, first_id, second_id, first_before, second_before, concurrent_rev) = first_app
        .scope(async || {
            let admin = User::factory().admin().create().await?;
            let other = category_id("Other").await;
            let snapshot = |topic: &KnowledgeTopic| {
                let topic = topic.clone();
                async move {
                    let aliases: Vec<(i64, String, String)> = KnowledgeTopicAlias::query()
                        .filter(KnowledgeTopicAlias::topic_id.eq(topic.id))
                        .order_by(KnowledgeTopicAlias::id.asc())
                        .get()
                        .await
                        .unwrap_or_default()
                        .into_iter()
                        .map(|alias| (alias.id, alias.key, alias.spelling))
                        .collect();
                    (topic.name.clone(), topic.category_id, aliases)
                }
            };
            let first = create!(KnowledgeTopic {
                name: "Concurrent First",
                category_id: other,
                status: TopicStatus::Accepted,
            })
            .await?;
            create!(KnowledgeTopicAlias {
                key: "concurrent first",
                topic_id: first.id,
                spelling: "Concurrent First",
            })
            .await?;
            let second = create!(KnowledgeTopic {
                name: "Concurrent Second",
                category_id: other,
                status: TopicStatus::Accepted,
            })
            .await?;
            create!(KnowledgeTopicAlias {
                key: "concurrent second",
                topic_id: second.id,
                spelling: "Concurrent Second",
            })
            .await?;
            let first_before = snapshot(&first).await;
            let second_before = snapshot(&second).await;
            Ok::<_, laravel::Error>((
                admin,
                first.id,
                second.id,
                first_before,
                second_before,
                revision().await?,
            ))
        })
        .await?;
    let first_url = format!("/admin/knowledge-vault/subjects/{first_id}");
    let second_url = format!("/admin/knowledge-vault/subjects/{second_id}");
    let first_request = first_app.patch(&first_url).acting_as(&concurrent_admin).json(json!({
        "name": "Concurrent First",
        "category_id": other_id,
        "aliases": ["Shared Alias"],
        "keep_old_name": false,
        "recognize_versions": false,
        "case_sensitive": false,
        "require_review": false,
        "revision": concurrent_rev,
    }));
    let second_request = second_app.patch(&second_url).acting_as(&concurrent_admin).json(json!({
        "name": "Concurrent Second",
        "category_id": other_id,
        "aliases": ["Shared Alias"],
        "keep_old_name": false,
        "recognize_versions": false,
        "case_sensitive": false,
        "require_review": false,
        "revision": concurrent_rev,
    }));
    let (first_response, second_response) = tokio::join!(first_request, second_request);
    let statuses = [first_response.status().as_u16(), second_response.status().as_u16()];
    assert!(
        statuses.iter().any(|status| (200..400).contains(status)),
        "one concurrent claim must succeed: {statuses:?}"
    );
    assert!(
        statuses.contains(&422),
        "one concurrent claim must be rejected: {statuses:?}"
    );
    first_app
        .scope(async || {
            let aliases = KnowledgeTopicAlias::query()
                .filter(KnowledgeTopicAlias::key.eq("shared alias"))
                .get()
                .await?;
            let owners = aliases.iter().map(|alias| alias.topic_id).collect::<HashSet<_>>().len();
            assert_eq!(owners, 1);
            let owner_id = aliases[0].topic_id;
            let snapshot = |topic_id: i64| async move {
                let topic = KnowledgeTopic::find_or_fail(topic_id).await?;
                let aliases: Vec<(i64, String, String)> = KnowledgeTopicAlias::query()
                    .filter(KnowledgeTopicAlias::topic_id.eq(topic_id))
                    .order_by(KnowledgeTopicAlias::id.asc())
                    .get()
                    .await?
                    .into_iter()
                    .map(|alias| (alias.id, alias.key, alias.spelling))
                    .collect();
                Ok::<_, laravel::Error>((topic.name, topic.category_id, aliases))
            };
            let first_after = snapshot(first_id).await?;
            let second_after = snapshot(second_id).await?;
            let (loser_before, loser_after) = if owner_id == first_id {
                (second_before, second_after)
            } else {
                (first_before, first_after)
            };
            assert_eq!(loser_after, loser_before);
            assert_eq!(revision().await?, concurrent_rev + 1);
            Ok::<(), laravel::Error>(())
        })
        .await?;

    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_management_reclaim(app: Application) -> laravel::Result<()> {
    async fn revision() -> laravel::Result<i64> {
        Ok(db::query!("SELECT revision FROM knowledge_catalog_state WHERE id = 1")
            .scalar()
            .await?
            .unwrap_or_default())
    }

    let admin = User::factory().admin().create().await?;
    let other_id = category_id("Other").await;
    let infrastructure_id = category_id("Infrastructure").await;

    let catalog = Catalog::load().await?;
    let job = knowledge_job(Some("Platform Engineer"), Some("Kube required."));
    let observations = [Observation {
        term: "Kube".into(),
        category: "Infrastructure".into(),
        intent: Intent::Required,
        evidence: "Kube required.".into(),
    }];
    let (pipeline, scan) = evaluated_job(&job, "https://example.org/jobs/reclaim-kube").await?;
    knowledge_actions::replace(&catalog, &pipeline, &scan, &job, Some(&observations), true).await?;
    let kube = KnowledgeTopic::first_where(KnowledgeTopic::name.eq("Kube"))
        .await?
        .expect("pending Kube");
    assert_eq!(kube.status, TopicStatus::Pending);
    assert_eq!(topic_link_count(kube.id).await?, 1);

    let before_dismiss = revision().await?;
    app.patch(format!("/admin/knowledge-vault/suggestions/{}", kube.id))
        .acting_as(&admin)
        .json(json!({ "action": "dismiss" }))
        .await
        .assert_redirect();
    assert_eq!(revision().await?, before_dismiss + 1);
    assert_eq!(
        KnowledgeTopic::find_or_fail(kube.id).await?.status,
        TopicStatus::Dismissed
    );
    assert_eq!(topic_link_count(kube.id).await?, 0);
    app.patch(format!("/admin/knowledge-vault/suggestions/{}", kube.id))
        .acting_as(&admin)
        .json(json!({ "action": "accept" }))
        .await
        .assert_status(422)
        .assert_invalid(&["action"]);
    app.patch(format!("/admin/knowledge-vault/suggestions/{}", kube.id))
        .acting_as(&admin)
        .json(json!({ "action": "merge", "target_id": catalog.lookup("Kubernetes").unwrap().id }))
        .await
        .assert_status(422)
        .assert_invalid(&["action"]);
    assert_eq!(
        KnowledgeTopic::find_or_fail(kube.id).await?.status,
        TopicStatus::Dismissed
    );

    let original = KnowledgeTopic::find_or_fail(kube.id).await?;
    let rev = revision().await?;
    app.post(format!("/admin/knowledge-vault/reclaims/{}", kube.id))
        .acting_as(&admin)
        .json(json!({ "target_id": null, "revision": rev }))
        .await
        .assert_redirect();
    assert_eq!(revision().await?, rev + 1);
    let reclaimed = KnowledgeTopic::find_or_fail(kube.id).await?;
    assert_eq!(reclaimed.id, original.id);
    assert_eq!(reclaimed.status, TopicStatus::Accepted);
    assert_eq!(reclaimed.name, "Kube");
    assert_eq!(topic_link_count(original.id).await?, 0);
    let catalog = Catalog::load().await?;
    assert_eq!(catalog.lookup("Kube").unwrap().id, original.id);
    let all_subjects = app
        .get("/admin/knowledge-vault?scope=all&q=Kube")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let names: Vec<&str> = all_subjects.page().props["topics"]
        .as_array()
        .expect("topics prop")
        .iter()
        .filter_map(|topic| topic["name"].as_str())
        .collect();
    assert!(names.contains(&"Kube"), "{names:?}");
    let rev_after_reclaim = revision().await?;
    app.post(format!("/admin/knowledge-vault/reclaims/{}", kube.id))
        .acting_as(&admin)
        .json(json!({ "target_id": null, "revision": rev }))
        .await
        .assert_status(422)
        .assert_invalid(&["revision"]);
    assert_eq!(revision().await?, rev_after_reclaim);

    // Separately merge a dismissed suggestion into an active target.
    let helm_job = knowledge_job(Some("Platform Engineer"), Some("Helm required."));
    let helm_observations = [Observation {
        term: "Helm".into(),
        category: "Infrastructure".into(),
        intent: Intent::Required,
        evidence: "Helm required.".into(),
    }];
    let (helm_pipeline, helm_scan) = evaluated_job(&helm_job, "https://example.org/jobs/reclaim-helm").await?;
    knowledge_actions::replace(
        &catalog,
        &helm_pipeline,
        &helm_scan,
        &helm_job,
        Some(&helm_observations),
        true,
    )
    .await?;
    let helm = KnowledgeTopic::first_where(KnowledgeTopic::name.eq("Helm"))
        .await?
        .expect("pending Helm");
    app.patch(format!("/admin/knowledge-vault/suggestions/{}", helm.id))
        .acting_as(&admin)
        .json(json!({ "action": "dismiss" }))
        .await
        .assert_redirect();
    assert_eq!(
        KnowledgeTopic::find_or_fail(helm.id).await?.status,
        TopicStatus::Dismissed
    );
    assert_eq!(topic_link_count(helm.id).await?, 0);
    let helm_id = helm.id;

    let target = create!(KnowledgeTopic {
        name: "Platform Tools",
        category_id: infrastructure_id,
        status: TopicStatus::Accepted,
    })
    .await?;
    create!(KnowledgeTopicAlias {
        key: "platform tools",
        topic_id: target.id,
        spelling: "Platform Tools",
    })
    .await?;
    let archived_target = create!(KnowledgeTopic {
        name: "Archived Target",
        category_id: other_id,
        status: TopicStatus::Accepted,
        archived_at: Some(laravel::now()),
    })
    .await?;
    create!(KnowledgeTopicAlias {
        key: "archived target",
        topic_id: archived_target.id,
        spelling: "Archived Target",
    })
    .await?;

    let rev = revision().await?;
    app.post(format!("/admin/knowledge-vault/reclaims/{helm_id}"))
        .acting_as(&admin)
        .json(json!({ "target_id": archived_target.id, "revision": rev }))
        .await
        .assert_status(422)
        .assert_invalid(&["target_id"]);
    assert_eq!(revision().await?, rev);
    assert_eq!(
        KnowledgeTopic::find_or_fail(helm_id).await?.status,
        TopicStatus::Dismissed
    );
    let alias_owner: Option<i64> = db::table("knowledge_topic_aliases")
        .filter(db::col("key").eq("helm"))
        .value("topic_id")
        .await?;
    assert_eq!(alias_owner, Some(helm_id));

    app.post(format!("/admin/knowledge-vault/reclaims/{helm_id}"))
        .acting_as(&admin)
        .json(json!({ "target_id": target.id, "revision": rev }))
        .await
        .assert_redirect();
    assert_eq!(revision().await?, rev + 1);
    assert!(KnowledgeTopic::find(helm_id).await?.is_none());
    assert_eq!(topic_link_count(helm_id).await?, 0);
    let alias_owner: i64 = db::table("knowledge_topic_aliases")
        .filter(db::col("key").eq("helm"))
        .value("topic_id")
        .await?
        .expect("helm alias owner");
    assert_eq!(alias_owner, target.id);
    let catalog = Catalog::load().await?;
    assert_eq!(catalog.lookup("Helm").unwrap().id, target.id);
    assert_eq!(catalog.lookup("Platform Tools").unwrap().id, target.id);

    app.post(format!("/admin/knowledge-vault/reclaims/{helm_id}"))
        .acting_as(&admin)
        .json(json!({ "target_id": target.id, "revision": rev }))
        .await
        .assert_status(422)
        .assert_invalid(&["revision"]);
    assert_eq!(revision().await?, rev + 1);
    assert_eq!(
        KnowledgeTopic::find_or_fail(target.id).await?.status,
        TopicStatus::Accepted
    );

    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_management_subject_settings(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let other_id = category_id("Other").await;
    for index in 0..27 {
        let name = format!("Batch Subject {index:02}");
        let topic = create!(KnowledgeTopic {
            name: name.as_str(),
            category_id: other_id,
            status: TopicStatus::Accepted,
        })
        .await?;
        create!(KnowledgeTopicAlias {
            key: &key(&name),
            topic_id: topic.id,
            spelling: name.as_str(),
        })
        .await?;
    }
    let dismissed = create!(KnowledgeTopic {
        name: "Recoverable Suggestion",
        category_id: other_id,
        status: TopicStatus::Dismissed,
    })
    .await?;
    create!(KnowledgeTopicAlias {
        key: "recoverable suggestion",
        topic_id: dismissed.id,
        spelling: "Recoverable Suggestion",
    })
    .await?;
    create!(KnowledgeTopicAlias {
        key: "recoverable alias",
        topic_id: dismissed.id,
        spelling: "Recoverable Alias",
    })
    .await?;
    let tie_first = create!(KnowledgeTopic {
        name: "Aaa Tie Subject",
        category_id: other_id,
        status: TopicStatus::Accepted,
    })
    .await?;
    let tie_second = create!(KnowledgeTopic {
        name: "Aaa Tie Subject",
        category_id: other_id,
        status: TopicStatus::Accepted,
    })
    .await?;
    let selected = create!(KnowledgeTopic {
        name: "Editor Subject",
        category_id: other_id,
        status: TopicStatus::Accepted,
        recognize_versions: true,
        case_sensitive: true,
        require_review: true,
    })
    .await?;
    create!(KnowledgeTopicAlias {
        key: "editor subject",
        topic_id: selected.id,
        spelling: "Editor Subject",
    })
    .await?;
    create!(KnowledgeTopicAlias {
        key: "editor alias",
        topic_id: selected.id,
        spelling: "Editor Alias",
    })
    .await?;

    let total: u64 = db::table("knowledge_topics")
        .filter(db::col("archived_at").is_null())
        .count()
        .await?;
    let page = app
        .get("/admin/knowledge-vault/settings?section=subjects")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    assert_eq!(page.page().props["section"], json!("subjects"));
    assert_eq!(page.page().props["subjects"].as_array().unwrap().len(), 25);
    assert_eq!(page.page().props["subject_pagination"]["total"], json!(total));
    assert_eq!(
        page.page().props["subject_pagination"]["last_page"],
        json!(total.div_ceil(25).max(1))
    );
    let second_page = app
        .get("/admin/knowledge-vault/settings?section=subjects&page=2")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let first_ids: Vec<i64> = page.page().props["subjects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_i64().unwrap())
        .collect();
    let second_ids: Vec<i64> = second_page.page().props["subjects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_i64().unwrap())
        .collect();
    assert!(first_ids.iter().all(|id| !second_ids.contains(id)));

    let tie_search = app
        .get("/admin/knowledge-vault/settings?section=subjects&q=aaa%20tie")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let tie_ids: Vec<i64> = tie_search.page().props["subjects"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["name"] == json!("Aaa Tie Subject"))
        .map(|row| row["id"].as_i64().unwrap())
        .collect();
    assert_eq!(tie_ids, vec![tie_first.id, tie_second.id]);

    let alias_search = app
        .get("/admin/knowledge-vault/settings?section=subjects&q=recoverable%20alias")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let found = alias_search.page().props["subjects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == json!(dismissed.id))
        .expect("dismissed suggestion found by alias");
    assert_eq!(found["status"], json!("dismissed"));
    assert_eq!(found["aliases"], json!(["Recoverable Alias"]));

    let editor = app
        .get(format!(
            "/admin/knowledge-vault/settings?section=subjects&topic_id={}",
            selected.id
        ))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let selected_subject = &editor.page().props["selected_subject"];
    assert_eq!(selected_subject["name"], json!("Editor Subject"));
    assert_eq!(selected_subject["aliases"], json!(["Editor Alias"]));
    assert_eq!(selected_subject["recognize_versions"], json!(true));
    assert_eq!(selected_subject["case_sensitive"], json!(true));
    assert_eq!(selected_subject["require_review"], json!(true));

    let job = knowledge_job(Some("Platform Engineer"), Some("Rust required."));
    let (pipeline, _scan) = evaluated_job(&job, "https://example.org/jobs/no-auto-reindex").await?;
    app.post("/admin/knowledge-vault/subjects")
        .acting_as(&admin)
        .json(json!({
            "name": "No Reindex Subject",
            "category_id": other_id,
            "aliases": ["No Reindex Alias"],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": 1,
        }))
        .await
        .assert_redirect();
    assert!(extraction_for(pipeline.id).await?.is_none());
    assert_eq!(pipeline_link_count(pipeline.id).await?, 0);
    Ok(())
}

#[cfg(not(feature = "standalone"))]
struct ArchivePrerequisite {
    admin: User,
    subject: KnowledgeTopic,
    active_lesson: KnowledgeChapter,
    archived_lesson: KnowledgeChapter,
    outline: KnowledgeChapter,
    child: KnowledgeTopic,
    pipeline: Pipeline,
    scan: Scan,
    job: JobPayload,
    original_decision: Option<String>,
}

#[cfg(not(feature = "standalone"))]
fn archive_lesson_content(solution: &str) -> Content {
    use app::services::knowledge::handbook::{Example, Lesson};
    Content::Lesson(Lesson {
        explanation: "Explain the objective.".into(),
        examples: vec![Example {
            explanation: "Worked example.".into(),
            code: None,
        }],
        exercise: "Practice.".into(),
        solution: solution.into(),
    })
}

#[cfg(not(feature = "standalone"))]
fn archive_outline_content(objectives: &[&str]) -> Content {
    use app::services::knowledge::handbook::Outline;
    Content::Outline(Outline {
        objectives: objectives.iter().map(|value| (*value).to_string()).collect(),
    })
}

#[cfg(not(feature = "standalone"))]
async fn ready_lesson(topic_id: i64, objective: &str, solution: &str) -> laravel::Result<KnowledgeChapter> {
    create!(KnowledgeChapter {
        topic_id,
        kind: ChapterKind::Lesson,
        objective: objective,
        objective_key: key(objective),
        state: ChapterState::Ready,
        attempt: 1,
        started_at: None,
        content: Some(db::Json(archive_lesson_content(solution))),
        model: Some("test-model".to_string()),
        generated_at: Some(laravel::now()),
        title: Some(objective.to_string()),
        edited_at: None,
        archived_at: None,
    })
    .await
}

#[cfg(not(feature = "standalone"))]
async fn archive_catalog_revision() -> laravel::Result<i64> {
    Ok(db::query!("SELECT revision FROM knowledge_catalog_state WHERE id = 1")
        .scalar()
        .await?
        .unwrap_or_default())
}

#[cfg(not(feature = "standalone"))]
async fn archive_prerequisite(app: &Application) -> laravel::Result<ArchivePrerequisite> {
    let admin = User::factory().admin().create().await?;
    let other_id = category_id("Other").await;
    let revision = archive_catalog_revision().await?;
    app.post("/admin/knowledge-vault/subjects")
        .acting_as(&admin)
        .json(json!({
            "name": "Artificial Intelligence",
            "category_id": other_id,
            "aliases": ["AI", "Retired alias"],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": true,
            "revision": revision,
        }))
        .await
        .assert_redirect();
    let subject = KnowledgeTopic::first_where(KnowledgeTopic::name.eq("Artificial Intelligence"))
        .await?
        .expect("archive prerequisite subject");
    let active_lesson = ready_lesson(subject.id, "Active objective", "ACTIVE_BODY_CANARY").await?;
    let archived_lesson = ready_lesson(subject.id, "Archived objective", "ARCHIVED_BODY_CANARY").await?;
    let outline = create!(KnowledgeChapter {
        topic_id: subject.id,
        kind: ChapterKind::Outline,
        objective: "",
        objective_key: "",
        state: ChapterState::Ready,
        attempt: 1,
        started_at: None,
        content: Some(db::Json(archive_outline_content(&[
            "Active objective",
            "Archived objective"
        ]))),
        model: Some("test-model".to_string()),
        generated_at: Some(laravel::now()),
        title: None::<String>,
        edited_at: None,
        archived_at: None,
    })
    .await?;
    let resource_url: String = db::table("knowledge_resources")
        .select(["url"])
        .order_by(db::col("id").asc())
        .value("url")
        .await?
        .expect("seeded reviewed resource");
    create!(KnowledgeResource {
        topic_id: subject.id,
        kind: "Docs",
        title: "Reviewed docs",
        url: resource_url,
    })
    .await?;
    let child = accepted_subject("AI Child", "Other", &["AI Child"]).await?;
    create!(KnowledgeTopicRelation {
        parent_id: subject.id,
        child_id: child.id,
        position: 0,
    })
    .await?;
    let job = knowledge_job(Some("AI Engineer"), Some("AI required."));
    let (pipeline, scan) = evaluated_job(&job, "https://example.org/jobs/archive-ai").await?;
    knowledge_actions::replace(&Catalog::load().await?, &pipeline, &scan, &job, Some(&[]), true).await?;
    let extraction = extraction_for(pipeline.id)
        .await?
        .expect("archive prerequisite extraction");
    app.patch(format!(
        "/admin/knowledge-vault/topics/{}/matches/{}",
        subject.id, pipeline.id
    ))
    .acting_as(&admin)
    .json(json!({"extraction_id": extraction.id, "decision": "required"}))
    .await
    .assert_redirect();
    app.post(format!(
        "/admin/knowledge-vault/archives/chapter/{}",
        archived_lesson.id
    ))
    .acting_as(&admin)
    .json(json!({"revision": 1}))
    .await
    .assert_redirect();
    let archived_lesson = KnowledgeChapter::find_or_fail(archived_lesson.id).await?;
    assert!(archived_lesson.archived_at.is_some());
    assert_eq!(archived_lesson.revision, 2);
    let original_decision = link(&pipeline, subject.id)
        .await?
        .expect("archive prerequisite link")
        .join
        .decision
        .clone();
    Ok(ArchivePrerequisite {
        admin,
        subject,
        active_lesson,
        archived_lesson,
        outline,
        child,
        pipeline,
        scan,
        job,
        original_decision,
    })
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_management_archive(app: Application) -> laravel::Result<()> {
    use laravel::time::ToSpan;

    let http = client::fake();
    let fixture = archive_prerequisite(&app).await?;
    let admin = fixture.admin.clone();
    let id = fixture.subject.id;
    let active_id = fixture.active_lesson.id;
    let archived_lesson_id = fixture.archived_lesson.id;
    let outline_id = fixture.outline.id;

    let initial_show = app
        .get(format!("/admin/knowledge-vault/topics/{id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let initial_props = initial_show.page().props.clone();
    let initial_chapters = initial_props["chapters"].as_array().expect("chapters");
    let visible_lessons: Vec<i64> = initial_chapters
        .iter()
        .filter(|chapter| chapter["kind"] == json!("lesson") && chapter["state"] == json!("ready"))
        .map(|chapter| chapter["id"].as_i64().expect("chapter id"))
        .collect();
    assert_eq!(visible_lessons, vec![active_id]);
    assert_eq!(
        initial_props["outline"]["objectives"][0]["chapter_id"],
        json!(active_id)
    );
    assert_eq!(
        initial_props["outline"]["objectives"][1]["chapter_id"],
        serde_json::Value::Null
    );
    let initial_serialized = serde_json::to_string(&initial_props)?;
    assert!(!initial_serialized.contains("ARCHIVED_BODY_CANARY"));
    let archived_direct = app
        .get(format!(
            "/admin/knowledge-vault/topics/{id}?chapter={archived_lesson_id}"
        ))
        .acting_as(&admin)
        .await;
    assert_eq!(archived_direct.status().as_u16(), 404);
    assert!(!archived_direct.text().contains("ARCHIVED_BODY_CANARY"));

    let provider_calls_before = http.sent().len();
    let archived_generation = app
        .post(format!("/admin/knowledge-vault/topics/{id}/chapters"))
        .acting_as(&admin)
        .json(json!({"kind": "lesson", "objective": "Archived objective"}))
        .await;
    assert_eq!(
        archived_generation.status().as_u16(),
        409,
        "{}",
        archived_generation.text()
    );
    let archived_body = archived_generation.json();
    assert!(
        archived_body["message"]
            .as_str()
            .is_some_and(|message| message.contains("archived")),
        "{}",
        archived_body
    );
    let restore_url = archived_body["restore_url"].as_str().unwrap_or_default();
    assert!(restore_url.contains("section=archive"), "{restore_url}");
    assert!(
        restore_url.contains(&format!("chapter_id={archived_lesson_id}")),
        "{restore_url}"
    );
    assert!(
        restore_url.contains(&format!("#chapter-{archived_lesson_id}")),
        "{restore_url}"
    );
    let new_provider_calls = http.sent().len() - provider_calls_before;
    assert_eq!(new_provider_calls, 0);

    db::table("knowledge_chapters")
        .filter(db::col("id").eq(outline_id))
        .update(laravel::db::values! { archived_at: Some(laravel::now()) })
        .await?;
    let archived_outline_generation = app
        .post(format!("/admin/knowledge-vault/topics/{id}/chapters"))
        .acting_as(&admin)
        .json(json!({"kind": "outline"}))
        .await;
    assert_eq!(
        archived_outline_generation.status().as_u16(),
        409,
        "{}",
        archived_outline_generation.text()
    );
    assert!(
        archived_outline_generation.json()["restore_url"]
            .as_str()
            .is_some_and(|url| {
                url.contains(&format!("chapter_id={outline_id}")) && url.contains(&format!("#chapter-{outline_id}"))
            })
    );
    assert_eq!(http.sent().len() - provider_calls_before, 0);
    db::table("knowledge_chapters")
        .filter(db::col("id").eq(outline_id))
        .update(laravel::db::values! { archived_at: None::<laravel::time::Timestamp> })
        .await?;

    for (method, url, body) in [
        (
            "POST",
            format!("/admin/knowledge-vault/archives/chapter/{outline_id}"),
            json!({"revision": 1}),
        ),
        (
            "PATCH",
            format!("/admin/knowledge-vault/archives/chapter/{outline_id}"),
            json!({"revision": 1}),
        ),
        (
            "DELETE",
            format!("/admin/knowledge-vault/archives/chapter/{outline_id}"),
            json!({
                "revision": 1,
                "confirmed": true,
                "impact": {"aliases": 0, "links": 0, "relations": 0, "resources": 0, "outlines": 1, "lessons": 0},
            }),
        ),
    ] {
        let response = match method {
            "POST" => app.post(&url),
            "PATCH" => app.patch(&url),
            _ => app.delete(&url),
        };
        response
            .acting_as(&admin)
            .json(body)
            .await
            .assert_status(422)
            .assert_invalid(&["revision"]);
    }
    let untouched_outline = KnowledgeChapter::find_or_fail(outline_id).await?;
    assert!(untouched_outline.archived_at.is_none());
    assert_eq!(untouched_outline.revision, 1);

    let live_claim = create!(KnowledgeChapter {
        topic_id: id,
        kind: ChapterKind::Lesson,
        objective: "Live objective",
        objective_key: key("Live objective"),
        state: ChapterState::Pending,
        attempt: 1,
        started_at: Some(laravel::now()),
        content: None,
        model: None,
        generated_at: None,
        title: Some("Live objective".to_string()),
        edited_at: None,
        archived_at: None,
    })
    .await?;
    let expired_started_at = laravel::now().minus(300.seconds()).timestamp();
    let expired_claim = create!(KnowledgeChapter {
        topic_id: id,
        kind: ChapterKind::Lesson,
        objective: "Expired objective",
        objective_key: key("Expired objective"),
        state: ChapterState::Pending,
        attempt: 1,
        started_at: Some(expired_started_at),
        content: None,
        model: None,
        generated_at: None,
        title: Some("Expired objective".to_string()),
        edited_at: None,
        archived_at: None,
    })
    .await?;

    let before_archive_revision = archive_catalog_revision().await?;
    let provider_calls_before = http.sent().len();
    app.post(format!("/admin/knowledge-vault/archives/subject/{id}"))
        .acting_as(&admin)
        .json(json!({"revision": before_archive_revision}))
        .await
        .assert_status(422)
        .assert_invalid(&["chapters"]);
    let new_provider_calls = http.sent().len() - provider_calls_before;
    assert_eq!(new_provider_calls, 0);
    assert_eq!(archive_catalog_revision().await?, before_archive_revision);
    assert!(KnowledgeTopic::find_or_fail(id).await?.archived_at.is_none());
    assert_eq!(
        KnowledgeChapter::find_or_fail(live_claim.id).await?.state,
        ChapterState::Pending
    );
    KnowledgeChapter::find_or_fail(live_claim.id).await?.delete().await?;

    let revision = archive_catalog_revision().await?;
    app.post(format!("/admin/knowledge-vault/archives/subject/{id}"))
        .acting_as(&admin)
        .json(json!({"revision": revision}))
        .await
        .assert_redirect();
    assert_eq!(archive_catalog_revision().await?, revision + 1);
    let archived_topic = KnowledgeTopic::find_or_fail(id).await?;
    assert_eq!(archived_topic.status, TopicStatus::Accepted);
    assert!(archived_topic.archived_at.is_some());
    let invalidated = KnowledgeChapter::find_or_fail(expired_claim.id).await?;
    assert_eq!(invalidated.state, ChapterState::Failed);
    assert!(invalidated.content.is_none());
    assert!(invalidated.model.is_none());
    assert!(invalidated.generated_at.is_none());
    let alias_owner: i64 = db::table("knowledge_topic_aliases")
        .filter(db::col("key").eq("ai"))
        .value("topic_id")
        .await?
        .expect("reserved alias owner");
    let id = fixture.subject.id;
    assert_eq!(alias_owner, id);
    assert_eq!(
        db::table("knowledge_resources")
            .filter(db::col("topic_id").eq(id))
            .count()
            .await?,
        1
    );
    assert_eq!(
        db::table("knowledge_topic_relations")
            .filter(db::any([db::col("parent_id").eq(id), db::col("child_id").eq(id),]))
            .count()
            .await?,
        1
    );
    assert_eq!(
        db::table("knowledge_chapters")
            .filter(db::col("topic_id").eq(id))
            .count()
            .await?,
        4
    );
    let carried = link(&fixture.pipeline, id).await?.expect("archived link preserved");
    assert_eq!(carried.join.decision, fixture.original_decision);
    let archived_child_lesson = KnowledgeChapter::find_or_fail(archived_lesson_id).await?;
    assert!(archived_child_lesson.archived_at.is_some());
    assert!(KnowledgeChapter::find_or_fail(outline_id).await?.archived_at.is_none());

    let archive_page = app
        .get("/admin/knowledge-vault/settings?section=archive")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    archive_page.equals("section", "archive");
    let archive_rows = archive_page.page().props["archive"].as_array().expect("archive rows");
    let subject_row = archive_rows
        .iter()
        .find(|row| row["kind"] == json!("subject") && row["id"] == json!(id))
        .expect("archived subject row");
    assert_eq!(subject_row["impact"]["aliases"], json!(3));
    assert_eq!(subject_row["impact"]["links"], json!(1));
    assert_eq!(subject_row["impact"]["relations"], json!(1));
    assert_eq!(subject_row["impact"]["resources"], json!(1));
    assert_eq!(subject_row["impact"]["outlines"], json!(1));
    assert_eq!(subject_row["impact"]["lessons"], 3);
    let lesson_row = archive_rows
        .iter()
        .find(|row| row["kind"] == json!("chapter") && row["id"] == json!(archived_lesson_id))
        .expect("archived lesson row");
    assert_eq!(lesson_row["parent_archived"], json!(true));
    assert_eq!(lesson_row["revision"], json!(2));

    let all_search = app
        .get("/admin/knowledge-vault?scope=all&q=artificial")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let topics = topics_prop(&all_search);
    assert!(topics.iter().all(|topic| topic["id"] != json!(id)));
    let navigation = all_search.page().props["navigation"]["categories"]
        .as_array()
        .expect("navigation categories");
    assert!(navigation.iter().all(|category| {
        category["topics"]
            .as_array()
            .is_some_and(|topics| topics.iter().all(|topic| topic["id"] != json!(id)))
    }));
    app.get(format!("/admin/knowledge-vault/topics/{id}"))
        .acting_as(&admin)
        .await
        .assert_status(404);
    app.post(format!("/admin/knowledge-vault/topics/{id}/chapters"))
        .acting_as(&admin)
        .json(json!({"kind": "outline"}))
        .await
        .assert_status(404);
    app.patch(format!("/admin/knowledge-vault/topics/{id}"))
        .acting_as(&admin)
        .json(json!({"category": "Languages"}))
        .await
        .assert_status(404);
    assert_eq!(
        KnowledgeTopic::find_or_fail(id).await?.category_id,
        category_id("Other").await
    );
    let version = initial_show.page().version.clone();
    app.get(format!("/admin/knowledge-vault/topics/{id}"))
        .header("x-inertia", "true")
        .header("x-inertia-version", &version)
        .header("x-inertia-partial-component", "admin/Knowledge/Show")
        .header("x-inertia-partial-data", "evidence")
        .acting_as(&admin)
        .await
        .assert_status(404);

    let child_show = app
        .get(format!("/admin/knowledge-vault/topics/{}", fixture.child.id))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    assert!(
        child_show.page().props["paths"]
            .as_array()
            .is_some_and(|paths| paths.is_empty()),
        "{}",
        child_show.page().props["paths"]
    );

    let suggestions = app
        .get("/admin/knowledge-vault/suggestions")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let merge_targets = suggestions.page().props["merge_targets"]
        .as_array()
        .expect("merge targets");
    assert!(merge_targets.iter().all(|target| target["id"] != json!(id)));
    assert_eq!(suggestions.page().props["pending_count"], json!(0));

    let hidden_job = knowledge_job(Some("AI Engineer"), Some("AI required."));
    let hidden_observations = [Observation {
        term: "AI".into(),
        category: "Other".into(),
        intent: Intent::Required,
        evidence: "AI required.".into(),
    }];
    let (hidden_pipeline, hidden_scan) =
        evaluated_job(&hidden_job, "https://example.org/jobs/archive-hidden-new").await?;
    let topic_count_before = KnowledgeTopic::query().count().await?;
    knowledge_actions::replace(
        &Catalog::load().await?,
        &hidden_pipeline,
        &hidden_scan,
        &hidden_job,
        Some(&hidden_observations),
        true,
    )
    .await?;
    assert_eq!(KnowledgeTopic::query().count().await?, topic_count_before);
    assert!(link(&hidden_pipeline, id).await?.is_none());
    assert_eq!(topic_link_count(id).await?, 1);
    assert_eq!(
        app.get("/admin/knowledge-vault/suggestions")
            .acting_as(&admin)
            .await
            .assert_ok()
            .assert_inertia()
            .page()
            .props["pending_count"],
        json!(0)
    );

    let old_extraction = extraction_for(fixture.pipeline.id).await?.expect("old extraction");
    knowledge_actions::replace(
        &Catalog::load().await?,
        &fixture.pipeline,
        &fixture.scan,
        &fixture.job,
        Some(&[]),
        true,
    )
    .await?;
    let new_extraction = extraction_for(fixture.pipeline.id).await?.expect("new extraction");
    assert_ne!(new_extraction.id, old_extraction.id);
    let carried = link(&fixture.pipeline, id)
        .await?
        .expect("archived link carried through replacement");
    assert_eq!(carried.join.extraction_id, new_extraction.id);
    assert_eq!(carried.join.decision, fixture.original_decision);
    assert!(
        KnowledgeChapter::find_or_fail(archived_lesson_id)
            .await?
            .archived_at
            .is_some()
    );

    let parent_archived_restore = app
        .patch(format!("/admin/knowledge-vault/archives/chapter/{archived_lesson_id}"))
        .acting_as(&admin)
        .json(json!({"revision": 2}))
        .await;
    parent_archived_restore.assert_status(422).assert_invalid(&["revision"]);
    app.post(format!("/admin/knowledge-vault/archives/chapter/{active_id}"))
        .acting_as(&admin)
        .json(json!({"revision": 1}))
        .await
        .assert_status(422)
        .assert_invalid(&["revision"]);
    app.delete(format!("/admin/knowledge-vault/archives/chapter/{archived_lesson_id}"))
        .acting_as(&admin)
        .json(json!({
            "revision": 2,
            "confirmed": true,
            "impact": {"aliases": 0, "links": 0, "relations": 0, "resources": 0, "outlines": 0, "lessons": 1},
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["revision"]);
    assert!(KnowledgeChapter::find_or_fail(active_id).await?.archived_at.is_none());
    assert!(
        KnowledgeChapter::find_or_fail(archived_lesson_id)
            .await?
            .archived_at
            .is_some()
    );

    let revision = archive_catalog_revision().await?;
    app.patch(format!("/admin/knowledge-vault/archives/subject/{id}"))
        .acting_as(&admin)
        .json(json!({"revision": revision}))
        .await
        .assert_redirect();
    assert_eq!(archive_catalog_revision().await?, revision + 1);
    assert!(KnowledgeTopic::find_or_fail(id).await?.archived_at.is_none());
    let restored_show = app
        .get(format!("/admin/knowledge-vault/topics/{id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let restored_props = restored_show.page().props.clone();
    let restart_chapters = restored_props["chapters"].as_array().expect("chapters");
    let visible_lessons_after_restore: Vec<i64> = restart_chapters
        .iter()
        .filter(|chapter| chapter["kind"] == json!("lesson") && chapter["state"] == json!("ready"))
        .map(|chapter| chapter["id"].as_i64().expect("chapter id"))
        .collect();
    assert_eq!(visible_lessons_after_restore, [active_id]);
    assert_eq!(
        restored_props["outline"]["objectives"][0]["chapter_id"],
        json!(active_id)
    );
    assert_eq!(
        restored_props["outline"]["objectives"][1]["chapter_id"],
        serde_json::Value::Null
    );
    let restored_serialized = serde_json::to_string(&restored_props)?;
    assert!(!restored_serialized.contains("ARCHIVED_BODY_CANARY"));
    assert_eq!(restored_props["topic"]["counts"]["postings"], json!(1));
    assert_eq!(restored_props["topic"]["counts"]["required"], json!(1));
    assert_eq!(
        app.get(format!(
            "/admin/knowledge-vault/topics/{id}?chapter={archived_lesson_id}"
        ))
        .acting_as(&admin)
        .await
        .status()
        .as_u16(),
        404
    );
    let restored_decision = link(&fixture.pipeline, id)
        .await?
        .expect("restored link")
        .join
        .decision
        .clone();
    let original_decision = fixture.original_decision.clone();
    assert_eq!(restored_decision, original_decision);
    assert_eq!(alias_owner, id);

    app.patch(format!("/admin/knowledge-vault/archives/chapter/{archived_lesson_id}"))
        .acting_as(&admin)
        .json(json!({"revision": 2}))
        .await
        .assert_redirect();
    let restored_lesson = KnowledgeChapter::find_or_fail(archived_lesson_id).await?;
    assert!(restored_lesson.archived_at.is_none());
    assert_eq!(restored_lesson.revision, 3);

    let revision = archive_catalog_revision().await?;
    app.post(format!("/admin/knowledge-vault/archives/subject/{id}"))
        .acting_as(&admin)
        .json(json!({"revision": revision}))
        .await
        .assert_redirect();
    let changed_job = knowledge_job(Some("AI Engineer"), Some("Unrelated gardening."));
    db::table("pipelines")
        .filter(db::col("id").eq(fixture.pipeline.id))
        .update(laravel::db::values! {
            payload: Some(serde_json::to_value(&changed_job)?),
        })
        .await?;
    knowledge_actions::replace(
        &Catalog::load().await?,
        &fixture.pipeline,
        &fixture.scan,
        &changed_job,
        Some(&[]),
        true,
    )
    .await?;
    assert_eq!(topic_link_count(id).await?, 0);

    // Dormant manual decisions survive an unchanged job and discard on changed text or source deletion.
    let revision = archive_catalog_revision().await?;
    app.post("/admin/knowledge-vault/subjects")
        .acting_as(&admin)
        .json(json!({
            "name": "Dormant Subject",
            "category_id": category_id("Other").await,
            "aliases": ["Dormant Term"],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": true,
            "revision": revision,
        }))
        .await
        .assert_redirect();
    let dormant_subject = KnowledgeTopic::first_where(KnowledgeTopic::name.eq("Dormant Subject"))
        .await?
        .expect("dormant subject");
    let dormant_job = knowledge_job(Some("Dormant Engineer"), Some("Dormant Term required."));
    let (dormant_pipeline, dormant_scan) = evaluated_job(&dormant_job, "https://example.org/jobs/dormant").await?;
    knowledge_actions::replace(
        &Catalog::load().await?,
        &dormant_pipeline,
        &dormant_scan,
        &dormant_job,
        Some(&[]),
        true,
    )
    .await?;
    let dormant_extraction = extraction_for(dormant_pipeline.id).await?.expect("dormant extraction");
    app.patch(format!(
        "/admin/knowledge-vault/topics/{}/matches/{}",
        dormant_subject.id, dormant_pipeline.id
    ))
    .acting_as(&admin)
    .json(json!({"extraction_id": dormant_extraction.id, "decision": "excluded"}))
    .await
    .assert_redirect();
    let revision = archive_catalog_revision().await?;
    app.patch(format!("/admin/knowledge-vault/subjects/{}", dormant_subject.id))
        .acting_as(&admin)
        .json(json!({
            "name": "Dormant Subject",
            "category_id": category_id("Other").await,
            "aliases": [],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": true,
            "revision": revision,
        }))
        .await
        .assert_redirect();
    knowledge_actions::replace(
        &Catalog::load().await?,
        &dormant_pipeline,
        &dormant_scan,
        &dormant_job,
        Some(&[]),
        true,
    )
    .await?;
    let dormant = link(&dormant_pipeline, dormant_subject.id)
        .await?
        .expect("dormant decision retained");
    assert!(!dormant.join.matched);
    assert_eq!(dormant.join.decision.as_deref(), Some("excluded"));
    let dormant_show = app
        .get(format!("/admin/knowledge-vault/topics/{}", dormant_subject.id))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    dormant_show
        .equals("topic.counts.postings", 0)
        .has_count("evidence.data", 0);
    let revision = archive_catalog_revision().await?;
    app.patch(format!("/admin/knowledge-vault/subjects/{}", dormant_subject.id))
        .acting_as(&admin)
        .json(json!({
            "name": "Dormant Subject",
            "category_id": category_id("Other").await,
            "aliases": ["Dormant Term"],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": true,
            "revision": revision,
        }))
        .await
        .assert_redirect();
    knowledge_actions::replace(
        &Catalog::load().await?,
        &dormant_pipeline,
        &dormant_scan,
        &dormant_job,
        Some(&[]),
        true,
    )
    .await?;
    let restored_dormant = link(&dormant_pipeline, dormant_subject.id)
        .await?
        .expect("dormant decision restored to live match");
    assert!(restored_dormant.join.matched);
    assert_eq!(restored_dormant.join.decision.as_deref(), Some("excluded"));
    assert_eq!(topic_link_count(dormant_subject.id).await?, 1);
    let revision = archive_catalog_revision().await?;
    app.patch(format!("/admin/knowledge-vault/subjects/{}", dormant_subject.id))
        .acting_as(&admin)
        .json(json!({
            "name": "Dormant Subject",
            "category_id": category_id("Other").await,
            "aliases": [],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": true,
            "revision": revision,
        }))
        .await
        .assert_redirect();
    knowledge_actions::replace(
        &Catalog::load().await?,
        &dormant_pipeline,
        &dormant_scan,
        &dormant_job,
        Some(&[]),
        true,
    )
    .await?;
    let changed_dormant_job = knowledge_job(Some("Dormant Engineer"), Some("Unrelated gardening."));
    db::table("pipelines")
        .filter(db::col("id").eq(dormant_pipeline.id))
        .update(laravel::db::values! {
            payload: Some(serde_json::to_value(&changed_dormant_job)?),
        })
        .await?;
    knowledge_actions::replace(
        &Catalog::load().await?,
        &dormant_pipeline,
        &dormant_scan,
        &changed_dormant_job,
        Some(&[]),
        true,
    )
    .await?;
    assert_eq!(topic_link_count(dormant_subject.id).await?, 0);
    let dormant_pipeline_id = dormant_pipeline.id;
    dormant_pipeline.delete().await?;
    assert_eq!(pipeline_link_count(dormant_pipeline_id).await?, 0);
    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_management_purge(app: Application) -> laravel::Result<()> {
    let fixture = archive_prerequisite(&app).await?;
    let admin = fixture.admin.clone();
    let id = fixture.subject.id;
    let archived_lesson_id = fixture.archived_lesson.id;
    let active_lesson_id = fixture.active_lesson.id;
    let outline_id = fixture.outline.id;

    let revision = archive_catalog_revision().await?;
    app.post(format!("/admin/knowledge-vault/archives/subject/{id}"))
        .acting_as(&admin)
        .json(json!({"revision": revision}))
        .await
        .assert_redirect();

    let other_subject = accepted_subject("Other Voting", "Other", &["Other Voting"]).await?;
    let other_job = knowledge_job(Some("Backend"), Some("Other Voting required."));
    let (other_pipeline, other_scan) = evaluated_job(&other_job, "https://example.org/jobs/other-vote").await?;
    knowledge_actions::replace(
        &Catalog::load().await?,
        &other_pipeline,
        &other_scan,
        &other_job,
        Some(&[]),
        true,
    )
    .await?;
    let before_votes: Vec<(i64, i64, String, Option<String>)> = db::table("knowledge_topic_pipeline")
        .select(["topic_id", "pipeline_id", "intent", "decision"])
        .filter(db::col("topic_id").eq(other_subject.id))
        .order_by(db::col("pipeline_id").asc())
        .get()
        .await?;
    assert_eq!(before_votes.len(), 1);
    let pipeline_before = db::table("pipelines")
        .select(["id", "url", "original_url", "status", "payload"])
        .filter(db::col("id").eq(fixture.pipeline.id))
        .first::<(i64, String, String, String, Option<String>)>()
        .await?;
    let scan_before = db::table("scans")
        .select(["id", "pipeline_id", "score", "decision", "summary"])
        .filter(db::col("id").eq(fixture.scan.id))
        .first::<(i64, i64, f64, String, String)>()
        .await?
        .expect("scan row");
    let extraction_before = extraction_for(fixture.pipeline.id).await?.expect("extraction");
    let pipeline_count_before = db::table("pipelines").count().await?;

    // Active targets cannot be purged.
    let active_revision = archive_catalog_revision().await?;
    app.delete(format!("/admin/knowledge-vault/archives/subject/{}", other_subject.id))
        .acting_as(&admin)
        .json(json!({
            "revision": active_revision,
            "confirmed": true,
            "impact": {"aliases": 2, "links": 1, "relations": 0, "resources": 0, "outlines": 0, "lessons": 0},
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["revision"]);
    assert!(KnowledgeTopic::find(other_subject.id).await?.is_some());
    let chapter_revision = KnowledgeChapter::find_or_fail(active_lesson_id).await?.revision;
    app.delete(format!("/admin/knowledge-vault/archives/chapter/{active_lesson_id}"))
        .acting_as(&admin)
        .json(json!({
            "revision": chapter_revision,
            "confirmed": true,
            "impact": {"aliases": 0, "links": 0, "relations": 0, "resources": 0, "outlines": 0, "lessons": 1},
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["revision"]);
    assert!(KnowledgeChapter::find(active_lesson_id).await?.is_some());

    // Make the displayed impact stale by adding an incident relation inside a transaction.
    create!(KnowledgeTopicRelation {
        parent_id: other_subject.id,
        child_id: id,
        position: 0,
    })
    .await?;
    let stale_impact = json!({
        "aliases": 3,
        "links": 1,
        "relations": 1,
        "resources": 1,
        "outlines": 1,
        "lessons": 2,
    });
    let purge_url = format!("/admin/knowledge-vault/archives/subject/{id}");
    let revision = archive_catalog_revision().await?;
    app.delete(&purge_url)
        .acting_as(&admin)
        .json(json!({"revision": revision, "confirmed": true, "impact": stale_impact}))
        .await
        .assert_status(422)
        .assert_invalid(&["impact"]);
    assert!(KnowledgeTopic::find(id).await?.is_some());

    let purge_impact = json!({
        "aliases": 3,
        "links": 1,
        "relations": 2,
        "resources": 1,
        "outlines": 1,
        "lessons": 2,
    });
    app.delete("/admin/knowledge-vault/archives/subject/999999999")
        .acting_as(&admin)
        .json(json!({"revision": revision, "confirmed": true, "impact": purge_impact}))
        .await
        .assert_status(404);
    app.delete(&purge_url)
        .acting_as(&admin)
        .json(json!({"revision": revision, "impact": purge_impact}))
        .await
        .assert_status(422)
        .assert_invalid(&["confirmed"]);
    app.delete(&purge_url)
        .acting_as(&admin)
        .json(json!({"revision": revision - 1, "confirmed": true, "impact": purge_impact}))
        .await
        .assert_status(422)
        .assert_invalid(&["revision"]);
    assert!(KnowledgeTopic::find(id).await?.is_some());

    // Archived children of an archived parent are inaccessible until the parent is restored.
    app.patch(format!("/admin/knowledge-vault/archives/chapter/{archived_lesson_id}"))
        .acting_as(&admin)
        .json(json!({"revision": 2}))
        .await
        .assert_status(422)
        .assert_invalid(&["revision"]);
    app.post(format!("/admin/knowledge-vault/archives/chapter/{active_lesson_id}"))
        .acting_as(&admin)
        .json(json!({"revision": chapter_revision}))
        .await
        .assert_status(422)
        .assert_invalid(&["revision"]);
    app.delete(format!("/admin/knowledge-vault/archives/chapter/{archived_lesson_id}"))
        .acting_as(&admin)
        .json(json!({
            "revision": 2,
            "confirmed": true,
            "impact": {"aliases": 0, "links": 0, "relations": 0, "resources": 0, "outlines": 0, "lessons": 1},
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["revision"]);
    assert!(KnowledgeChapter::find(archived_lesson_id).await?.is_some());
    assert!(KnowledgeChapter::find(active_lesson_id).await?.is_some());

    // Outlines cannot be archived, restored or purged directly.
    for (method, body) in [
        ("POST", json!({"revision": 1})),
        ("PATCH", json!({"revision": 1})),
        (
            "DELETE",
            json!({
                "revision": 1,
                "confirmed": true,
                "impact": {"aliases": 0, "links": 0, "relations": 0, "resources": 0, "outlines": 1, "lessons": 0},
            }),
        ),
    ] {
        let url = format!("/admin/knowledge-vault/archives/chapter/{outline_id}");
        let response = match method {
            "POST" => app.post(&url),
            "PATCH" => app.patch(&url),
            _ => app.delete(&url),
        };
        response
            .acting_as(&admin)
            .json(body)
            .await
            .assert_status(422)
            .assert_invalid(&["revision"]);
    }
    assert!(KnowledgeChapter::find_or_fail(outline_id).await?.archived_at.is_none());
    assert!(KnowledgeTopic::find(id).await?.is_some());

    let revision = archive_catalog_revision().await?;
    app.delete(&purge_url)
        .acting_as(&admin)
        .json(json!({"revision": revision, "confirmed": true, "impact": purge_impact}))
        .await
        .assert_redirect();
    assert_eq!(archive_catalog_revision().await?, revision + 1);
    assert!(KnowledgeTopic::find(id).await?.is_none());

    assert_eq!(
        db::table("knowledge_topic_aliases")
            .filter(db::col("topic_id").eq(id))
            .count()
            .await?,
        0
    );
    assert_eq!(
        db::table("knowledge_topic_relations")
            .filter(db::any([db::col("parent_id").eq(id), db::col("child_id").eq(id),]))
            .count()
            .await?,
        0
    );
    assert_eq!(
        db::table("knowledge_resources")
            .filter(db::col("topic_id").eq(id))
            .count()
            .await?,
        0
    );
    assert_eq!(
        db::table("knowledge_chapters")
            .filter(db::col("topic_id").eq(id))
            .count()
            .await?,
        0
    );
    assert_eq!(
        db::table("knowledge_topic_pipeline")
            .filter(db::col("topic_id").eq(id))
            .count()
            .await?,
        0
    );
    assert!(KnowledgeTopic::find(fixture.child.id).await?.is_some());
    assert!(KnowledgeTopic::find(other_subject.id).await?.is_some());

    let pipeline_after = db::table("pipelines")
        .select(["id", "url", "original_url", "status", "payload"])
        .filter(db::col("id").eq(fixture.pipeline.id))
        .first::<(i64, String, String, String, Option<String>)>()
        .await?;
    assert_eq!(pipeline_after, pipeline_before);
    let scan_after = db::table("scans")
        .select(["id", "pipeline_id", "score", "decision", "summary"])
        .filter(db::col("id").eq(fixture.scan.id))
        .first::<(i64, i64, f64, String, String)>()
        .await?;
    assert_eq!(scan_after, Some(scan_before));
    assert_eq!(db::table("pipelines").count().await?, pipeline_count_before);
    assert_eq!(
        extraction_for(fixture.pipeline.id).await?.map(|row| row.id),
        Some(extraction_before.id)
    );
    let other_subject_votes: Vec<(i64, i64, String, Option<String>)> = db::table("knowledge_topic_pipeline")
        .select(["topic_id", "pipeline_id", "intent", "decision"])
        .filter(db::col("topic_id").eq(other_subject.id))
        .order_by(db::col("pipeline_id").asc())
        .get()
        .await?;
    assert_eq!(other_subject_votes, before_votes);
    let catalog = Catalog::load().await?;
    assert!(catalog.lookup("Retired alias").is_none());

    // A released spelling can reappear as a new suggestion after its owner is purged.
    let release_job = knowledge_job(Some("Platform Engineer"), Some("Retired alias required."));
    let release_observations = [Observation {
        term: "Retired alias".into(),
        category: "Other".into(),
        intent: Intent::Required,
        evidence: "Retired alias required.".into(),
    }];
    let (release_pipeline, release_scan) =
        evaluated_job(&release_job, "https://example.org/jobs/released-alias").await?;
    knowledge_actions::replace(
        &catalog,
        &release_pipeline,
        &release_scan,
        &release_job,
        Some(&release_observations),
        true,
    )
    .await?;
    let suggested = KnowledgeTopic::first_where(KnowledgeTopic::name.eq("Retired alias"))
        .await?
        .expect("released alias suggestion");
    assert_eq!(suggested.status, TopicStatus::Pending);
    assert_ne!(suggested.id, id);
    let released_page = app
        .get("/admin/knowledge-vault/suggestions")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    assert!(
        released_page.page().props["suggestions"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["name"] == json!("Retired alias")))
    );

    // An individually archived lesson is purged by row revision without touching its parent.
    let revision = archive_catalog_revision().await?;
    app.post("/admin/knowledge-vault/subjects")
        .acting_as(&admin)
        .json(json!({
            "name": "Lesson Owner",
            "category_id": category_id("Other").await,
            "aliases": [],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": revision,
        }))
        .await
        .assert_redirect();
    let lesson_owner = KnowledgeTopic::first_where(KnowledgeTopic::name.eq("Lesson Owner"))
        .await?
        .expect("lesson owner");
    let owner_lesson = ready_lesson(lesson_owner.id, "Owner objective", "OWNER_BODY").await?;
    let owner_outline = create!(KnowledgeChapter {
        topic_id: lesson_owner.id,
        kind: ChapterKind::Outline,
        objective: "",
        objective_key: "",
        state: ChapterState::Ready,
        attempt: 1,
        started_at: None,
        content: Some(db::Json(archive_outline_content(&["Owner objective"]))),
        model: Some("test-model".to_string()),
        generated_at: Some(laravel::now()),
        title: None::<String>,
        edited_at: None,
        archived_at: None,
    })
    .await?;
    app.post(format!("/admin/knowledge-vault/archives/chapter/{}", owner_lesson.id))
        .acting_as(&admin)
        .json(json!({"revision": 1}))
        .await
        .assert_redirect();
    app.patch(format!("/admin/knowledge-vault/archives/chapter/{}", owner_lesson.id))
        .acting_as(&admin)
        .json(json!({"revision": 2}))
        .await
        .assert_redirect();
    assert_eq!(KnowledgeChapter::find_or_fail(owner_lesson.id).await?.revision, 3);
    app.post(format!("/admin/knowledge-vault/archives/chapter/{}", owner_lesson.id))
        .acting_as(&admin)
        .json(json!({"revision": 3}))
        .await
        .assert_redirect();
    let lesson_impact = json!({
        "aliases": 0,
        "links": 0,
        "relations": 0,
        "resources": 0,
        "outlines": 0,
        "lessons": 1,
    });
    app.delete(format!("/admin/knowledge-vault/archives/chapter/{}", owner_lesson.id))
        .acting_as(&admin)
        .json(json!({"revision": 3, "confirmed": true, "impact": lesson_impact}))
        .await
        .assert_status(422)
        .assert_invalid(&["revision"]);
    app.delete(format!("/admin/knowledge-vault/archives/chapter/{}", owner_lesson.id))
        .acting_as(&admin)
        .json(json!({"revision": 4, "impact": lesson_impact}))
        .await
        .assert_status(422)
        .assert_invalid(&["confirmed"]);
    app.delete(format!(
        "/admin/knowledge-vault/archives/chapter/{}",
        owner_lesson.id
    ))
    .acting_as(&admin)
    .json(json!({"revision": 4, "confirmed": true, "impact": {"aliases": 0, "links": 0, "relations": 0, "resources": 0, "outlines": 0, "lessons": 9}}))
    .await
    .assert_status(422)
    .assert_invalid(&["impact"]);
    app.delete(format!("/admin/knowledge-vault/archives/chapter/{}", owner_lesson.id))
        .acting_as(&admin)
        .json(json!({"revision": 4, "confirmed": true, "impact": lesson_impact}))
        .await
        .assert_redirect();
    assert!(KnowledgeChapter::find(owner_lesson.id).await?.is_none());
    assert!(KnowledgeTopic::find(lesson_owner.id).await?.is_some());
    assert!(KnowledgeChapter::find(owner_outline.id).await?.is_some());
    Ok(())
}

#[derive(Deserialize)]
struct QualityCorpus {
    cases: Vec<QualityCase>,
}

#[derive(Deserialize)]
struct QualityCase {
    id: String,
    title: String,
    description: String,
    #[serde(default)]
    hints: Vec<Observation>,
    expected: Vec<ExpectedFinding>,
}

#[derive(Deserialize)]
struct ExpectedFinding {
    name: String,
    intent: Intent,
    quote: String,
}

#[laravel::test(app = sqlite)]
async fn knowledge_quality_corpus(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let corpus: QualityCorpus =
        serde_json::from_str(include_str!("fixtures/knowledge/jobs.json")).expect("valid quality corpus");
    let mut true_positives = 0usize;
    let mut false_positives = 0usize;
    let mut false_negatives = 0usize;
    let mut wrong_intent_pairs = 0usize;
    let mut duplicate_links = 0usize;
    let mut unsupported_quotes = 0usize;

    for case in &corpus.cases {
        let job = knowledge_job(Some(&case.title), Some(&case.description));
        let findings = classify(&catalog, &job, &case.hints);

        let mut terms = HashSet::new();
        for finding in &findings {
            if !terms.insert(finding.term.as_str()) {
                duplicate_links += 1;
                println!("duplicate link case={} topic={}", case.id, finding.term);
            }
            for passage in &finding.passages {
                let text = match passage.field {
                    Field::Title => case.title.as_str(),
                    Field::Description => case.description.as_str(),
                };
                if text.get(passage.span.clone()) != Some(passage.excerpt.as_str()) {
                    unsupported_quotes += 1;
                    println!(
                        "unsupported returned passage case={} topic={} excerpt={:?} span={:?}",
                        case.id, finding.term, passage.excerpt, passage.span
                    );
                }
            }
        }

        let mut expected_names = HashSet::new();
        for expected in &case.expected {
            assert!(
                expected_names.insert(expected.name.as_str()),
                "duplicate expected topic {} in {}",
                expected.name,
                case.id
            );
            let matched = findings
                .iter()
                .any(|finding| finding.term == expected.name && finding.intent == expected.intent);
            if matched {
                true_positives += 1;
            } else {
                false_negatives += 1;
                let actual: Vec<_> = findings
                    .iter()
                    .filter(|finding| finding.term == expected.name)
                    .map(|finding| finding.intent.as_str())
                    .collect();
                println!(
                    "false negative case={} expected=({}, {}) quote={:?} actual_intents={:?}",
                    case.id,
                    expected.name,
                    expected.intent.as_str(),
                    expected.quote,
                    actual
                );
            }
            if let Some(wrong) = findings
                .iter()
                .find(|finding| finding.term == expected.name && finding.intent != expected.intent)
            {
                wrong_intent_pairs += 1;
                println!(
                    "wrong intent case={} topic={} expected={} actual={}",
                    case.id,
                    expected.name,
                    expected.intent.as_str(),
                    wrong.intent.as_str()
                );
            }
            let literal_in_source = case.title.contains(&expected.quote) || case.description.contains(&expected.quote);
            let supported_by_passage = findings.iter().any(|finding| {
                finding.term == expected.name
                    && finding
                        .passages
                        .iter()
                        .any(|passage| passage.excerpt.contains(&expected.quote))
            });
            if !literal_in_source || !supported_by_passage {
                unsupported_quotes += 1;
                println!(
                    "unsupported expected quote case={} topic={} quote={:?} in_source={} in_passage={}",
                    case.id, expected.name, expected.quote, literal_in_source, supported_by_passage
                );
            }
        }

        for finding in &findings {
            let expected_match = case
                .expected
                .iter()
                .any(|expected| expected.name == finding.term && expected.intent == finding.intent);
            if !expected_match {
                false_positives += 1;
                println!(
                    "false positive case={} topic={} intent={}",
                    case.id,
                    finding.term,
                    finding.intent.as_str()
                );
            }
        }
    }

    let total_cases = corpus.cases.len();
    let negative_cases = corpus.cases.iter().filter(|case| case.expected.is_empty()).count();
    let positive_cases = total_cases - negative_cases;
    let expected_tuples = true_positives + false_negatives;
    let predicted_tuples = true_positives + false_positives;
    let precision = true_positives as f64 / predicted_tuples as f64;
    let recall = true_positives as f64 / expected_tuples as f64;
    println!(
        "knowledge_quality corpus: {total_cases} hand-labelled cases ({positive_cases} positive, {negative_cases} negative-only)"
    );
    println!("knowledge_quality expected positive (job, topic, intent) tuples: {expected_tuples}");
    println!("knowledge_quality precision: {true_positives}/{predicted_tuples} = {precision:.4} (TP/(TP+FP))");
    println!("knowledge_quality recall: {true_positives}/{expected_tuples} = {recall:.4} (TP/(TP+FN))");
    println!("knowledge_quality wrong-intent pairs: {wrong_intent_pairs}");
    println!("knowledge_quality duplicate links: {duplicate_links}");
    println!("knowledge_quality unsupported quotes: {unsupported_quotes}");

    assert!(total_cases >= 30, "corpus must contain at least 30 cases");
    assert!(negative_cases > 0, "corpus must contain negative-only cases");
    assert_eq!((positive_cases, expected_tuples), (33, 103));
    assert_eq!(
        (false_positives, false_negatives, duplicate_links, unsupported_quotes),
        (0, 0, 0, 0)
    );
    assert_eq!(wrong_intent_pairs, 0);
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_quality_full_description(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let prose = "We build thoughtful tools for teams. ";
    let unrelated: String = prose.repeat(1000).chars().take(35_000).collect();
    assert_eq!(unrelated.chars().count(), 35_000);
    let mut description = unrelated;
    for _ in 0..100 {
        description.push_str("K8s / Kubernetes required. ");
    }
    description.push_str("Rust required.");

    let started = Instant::now();
    let findings = classify(
        &catalog,
        &knowledge_job(Some("Platform Engineer"), Some(&description)),
        &[],
    );
    let elapsed = started.elapsed();
    let counted_names: Vec<&str> = findings.iter().map(|finding| finding.term.as_str()).collect();
    println!(
        "knowledge_quality full description: {} chars, {} findings, elapsed {:?}",
        description.chars().count(),
        findings.len(),
        elapsed
    );
    assert_eq!(counted_names, ["Kubernetes", "Rust"]);
    assert!(findings.iter().all(|finding| finding.intent == Intent::Required));
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_catalog_rejects_cycle(_app: Application) -> laravel::Result<()> {
    let other = category_id("Other").await;
    let a = create!(KnowledgeTopic {
        name: "A",
        category_id: other,
        status: TopicStatus::Accepted
    })
    .await?;
    let b = create!(KnowledgeTopic {
        name: "B",
        category_id: other,
        status: TopicStatus::Accepted
    })
    .await?;
    for (parent_id, child_id) in [(a.id, b.id), (b.id, a.id)] {
        create!(KnowledgeTopicRelation {
            parent_id,
            child_id,
            position: 0
        })
        .await?;
    }
    let result = Catalog::load().await;
    assert!(result.is_err());
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_catalog_has_reviewed_resources_once_per_topic(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let rust = catalog.lookup("Rustlang").unwrap();
    assert_eq!(rust.status, TopicStatus::Accepted);
    let rust_resources = KnowledgeResource::query()
        .filter(KnowledgeResource::topic_id.eq(rust.id))
        .get()
        .await?;
    assert_eq!(rust_resources.len(), 3);
    let duplicate = db::transaction(async |_| {
        create!(KnowledgeResource {
            topic_id: rust.id,
            kind: "Book",
            title: "Another title",
            url: "https://doc.rust-lang.org/book/",
        })
        .await
    })
    .await;
    assert!(duplicate.is_err());

    let unreviewed = create!(KnowledgeResource {
        topic_id: rust.id,
        kind: "Tutorial",
        title: "Outside the catalog",
        url: "https://example.org/unknown",
    })
    .await;
    assert!(unreviewed.is_err());
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_catalog_shares_evidence_until_the_extraction_is_deleted(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let topic = catalog.lookup("K8s").unwrap();
    let url = "https://example.org/jobs/1";
    let pipeline = create!(Pipeline {
        url,
        original_url: url,
        status: PipelineStatus::Evaluated
    })
    .await?;
    let cv = Cv::query().first_or_fail().await?;
    let scan = create!(Scan {
        pipeline_id: pipeline.id,
        cv_id: cv.id,
        score: 3.0,
        decision: Decision::Consider,
        archetype: "ai",
        confidence: Confidence::Medium,
        summary: "Strong fit",
        evaluation: db::Json(serde_json::from_value(json!({
            "score": 3.0, "decision": "consider", "archetype": "ai", "confidence": "medium",
            "summary": "Strong fit", "dimensions": [], "strengths": [], "gaps": [], "red_flags": [],
            "requirements": [], "next_action": "Apply."
        }))?),
        model: "test/model",
        evaluated_at: laravel::now(),
    })
    .await?;
    let extraction = create!(KnowledgeExtraction {
        pipeline_id: pipeline.id,
        scan_id: scan.id,
        fingerprint: "test",
        contract: 1,
        complete: true,
    })
    .await?;
    let evidence = || {
        joined!(TopicEvidence {
            extraction_id: extraction.id,
            intent: "required",
            passages: db::Json(vec![]),
            decision: None::<String>,
        })
    };
    pipeline.topics().attach((topic, evidence())).await?;
    let linked = topic.pipelines().joined().find_or_fail(pipeline.id).await?;
    assert_eq!(linked.join.extraction_id, extraction.id);
    assert_eq!(linked.join.intent, "required");
    assert!(linked.join.passages.is_empty());
    assert!(topic.pipelines().attach((&pipeline, evidence())).await.is_err());
    extraction.delete().await?;
    assert!(pipeline.topics().get().await?.is_empty());
    Ok(())
}

async fn evaluated_job(job: &JobPayload, url: &str) -> laravel::Result<(Pipeline, Scan)> {
    evaluated_job_with_requirements(job, url, vec![]).await
}

async fn evaluated_job_with_requirements(
    job: &JobPayload,
    url: &str,
    requirements: Vec<RequirementMatch>,
) -> laravel::Result<(Pipeline, Scan)> {
    let pipeline = create!(Pipeline {
        url,
        original_url: url,
        status: PipelineStatus::Evaluated,
        payload: Some(serde_json::to_value(job)?),
    })
    .await?;
    let cv = Cv::query().first_or_fail().await?;
    let evaluation = Evaluation {
        score: 3.0,
        decision: Decision::Consider,
        archetype: "ai".into(),
        confidence: Confidence::Medium,
        summary: "Strong fit".into(),
        dimensions: vec![],
        strengths: vec![],
        gaps: vec![],
        red_flags: vec![],
        requirements,
        next_action: "Apply.".into(),
    };
    let scan = create!(Scan {
        pipeline_id: pipeline.id,
        cv_id: cv.id,
        score: 3.0,
        decision: Decision::Consider,
        archetype: "ai",
        confidence: Confidence::Medium,
        summary: "Strong fit",
        evaluation: db::Json(evaluation),
        model: "test/model",
        evaluated_at: laravel::now(),
    })
    .await?;
    Ok((pipeline, scan))
}

async fn extraction_for(pipeline_id: i64) -> laravel::Result<Option<KnowledgeExtraction>> {
    KnowledgeExtraction::first_where(KnowledgeExtraction::pipeline_id.eq(pipeline_id)).await
}

async fn link(
    pipeline: &Pipeline,
    topic_id: i64,
) -> laravel::Result<Option<laravel::model::Joined<KnowledgeTopic, TopicEvidence>>> {
    pipeline.topics().joined().find(topic_id).await
}

async fn topic_link_count(topic_id: i64) -> laravel::Result<usize> {
    Ok(db::table("knowledge_topic_pipeline")
        .filter(db::col("topic_id").eq(topic_id))
        .count()
        .await? as usize)
}

async fn pipeline_link_count(pipeline_id: i64) -> laravel::Result<usize> {
    Ok(db::table("knowledge_topic_pipeline")
        .filter(db::col("pipeline_id").eq(pipeline_id))
        .count()
        .await? as usize)
}

#[laravel::test(app = sqlite)]
async fn knowledge_reuse_exact_inputs(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let job = knowledge_job(Some("Platform Engineer"), Some("Rust required. K8s is a plus."));
    let (candidate, scan) = evaluated_job(&job, "https://example.org/jobs/reuse-hit").await?;
    let (incomplete, incomplete_scan) = evaluated_job(&job, "https://example.org/jobs/reuse-incomplete").await?;
    let partial = [Observation {
        term: "K8s".into(),
        category: "Infrastructure".into(),
        intent: Intent::Preferred,
        evidence: "K8s is a plus.".into(),
    }];

    knowledge_actions::replace(&catalog, &incomplete, &incomplete_scan, &job, Some(&partial), false).await?;
    knowledge_actions::replace(&catalog, &candidate, &scan, &job, Some(&[]), true).await?;

    let prepared = prepare(&job).await?;
    assert_eq!(prepared.cached, Some(vec![]));
    assert!(matches!(prepared.mode, ScoreMode::Standard));

    let mut other_company = job.clone();
    other_company.company = Some("Globex".into());
    other_company.location = Some("Elsewhere".into());
    other_company.apply_url = Some("https://example.org/apply".into());
    let prepared = prepare(&other_company).await?;
    assert_eq!(prepared.cached, Some(vec![]));
    assert!(matches!(prepared.mode, ScoreMode::Standard));

    for changed in [
        knowledge_job(Some("Platform Engineer"), Some("Rust is not required. K8s is a plus.")),
        knowledge_job(Some("Platform Engineer"), Some("rust required. K8s is a plus.")),
        knowledge_job(Some("Platform Engineer"), Some("Rust required.\nK8s is a plus.")),
        knowledge_job(Some("Senior Platform Engineer"), Some("Rust required. K8s is a plus.")),
    ] {
        let prepared = prepare(&changed).await?;
        assert!(prepared.cached.is_none());
        assert!(matches!(prepared.mode, ScoreMode::Discover(_)));
    }

    let mut stored = extraction_for(candidate.id).await?.unwrap();
    update!(stored { complete: false }).await?;
    let prepared = prepare(&job).await?;
    assert!(prepared.cached.is_none());
    assert!(matches!(prepared.mode, ScoreMode::Discover(_)));

    let mut stored = extraction_for(candidate.id).await?.unwrap();
    update!(stored { complete: true }).await?;
    let changed = knowledge_job(Some("Staff Platform Engineer"), Some("Rust required. K8s is a plus."));
    let forced = fingerprint(&changed);
    let mut stored = extraction_for(candidate.id).await?.unwrap();
    update!(stored { fingerprint: forced }).await?;
    let prepared = prepare(&changed).await?;
    assert!(prepared.cached.is_none());
    assert!(matches!(prepared.mode, ScoreMode::Discover(_)));
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_reuse_supplies_only_visible_spellings(_app: Application) -> laravel::Result<()> {
    let mut job = knowledge_job(
        Some("Rust Engineer"),
        Some(&format!("Python required. {} Docker required.", "a".repeat(30_000))),
    );
    job.company = Some("Kubernetes".into());
    let prepared = prepare(&job).await?;
    assert!(prepared.cached.is_none());
    match &prepared.mode {
        ScoreMode::Discover(known) => {
            let spellings: Vec<&str> = known.iter().map(String::as_str).collect();
            assert_eq!(spellings, ["Rust", "Python"]);
        }
        ScoreMode::Standard => panic!("expected discovery mode"),
    }
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_reuse_lookup_failure_falls_back_safely(_app: Application) -> laravel::Result<()> {
    let job = knowledge_job(Some("Platform Engineer"), Some("Rust required."));
    db::query!("DROP TABLE knowledge_extractions").statement().await?;
    let prepared = prepare(&job).await?;
    assert!(prepared.cached.is_none());
    assert!(matches!(prepared.mode, ScoreMode::Standard));
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_reuse_replaces_one_vote(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let kubernetes_id = catalog.lookup("K8s").unwrap().id;
    let original_job = knowledge_job(Some("Platform Engineer"), Some("K8s and Kubernetes required."));
    let (first, first_scan) = evaluated_job(&original_job, "https://example.org/jobs/vote-1").await?;
    let second_job = knowledge_job(Some("Backend Engineer"), Some("Kubernetes preferred."));
    let (second, second_scan) = evaluated_job(&second_job, "https://example.org/jobs/vote-2").await?;

    let mut counts = Vec::new();
    knowledge_actions::replace(&catalog, &first, &first_scan, &original_job, Some(&[]), true).await?;
    let first_extraction_id = extraction_for(first.id).await?.unwrap().id;
    counts.push(topic_link_count(kubernetes_id).await?);

    knowledge_actions::replace(&catalog, &first, &first_scan, &original_job, Some(&[]), true).await?;
    let second_extraction = extraction_for(first.id).await?.unwrap();
    assert_ne!(second_extraction.id, first_extraction_id);
    counts.push(topic_link_count(kubernetes_id).await?);

    knowledge_actions::replace(&catalog, &second, &second_scan, &second_job, Some(&[]), true).await?;
    counts.push(topic_link_count(kubernetes_id).await?);

    let no_requirements = knowledge_job(Some("Platform Engineer"), Some("We build reliable tools for teams."));
    let mut first_row = Pipeline::find_or_fail(first.id).await?;
    let payload = Some(serde_json::to_value(&no_requirements)?);
    update!(first_row { payload }).await?;
    knowledge_actions::replace(&catalog, &first, &first_scan, &no_requirements, Some(&[]), true).await?;
    counts.push(topic_link_count(kubernetes_id).await?);
    assert_eq!(counts, [1, 1, 2, 1]);

    let zero_match = extraction_for(first.id).await?.unwrap();
    assert!(zero_match.complete);
    assert_eq!(zero_match.observations, Some(json!([])));
    assert_eq!(zero_match.fingerprint, fingerprint(&no_requirements));
    assert_eq!(zero_match.contract, EXTRACTION_CONTRACT);

    let second_row = Pipeline::find_or_fail(second.id).await?;
    second_row.delete().await?;
    assert_eq!(topic_link_count(kubernetes_id).await?, 0);
    assert!(KnowledgeTopic::find(kubernetes_id).await?.is_some());
    let prepared = prepare(&original_job).await?;
    assert!(prepared.cached.is_none());
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_replace_claims_pending_terms_once_and_suppresses_dismissed(
    _app: Application,
) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let job = knowledge_job(
        Some("Platform Engineer"),
        Some("Experience with OpenTofu is a plus. Kubernetes required."),
    );
    let (first, first_scan) = evaluated_job(&job, "https://example.org/jobs/pending-1").await?;
    let (second, second_scan) = evaluated_job(&job, "https://example.org/jobs/pending-2").await?;
    let observations = [Observation {
        term: "OpenTofu".into(),
        category: "Infrastructure".into(),
        intent: Intent::Preferred,
        evidence: "Experience with OpenTofu is a plus.".into(),
    }];

    knowledge_actions::replace(&catalog, &first, &first_scan, &job, Some(&observations), true).await?;
    knowledge_actions::replace(&catalog, &second, &second_scan, &job, Some(&observations), true).await?;

    let pending = KnowledgeTopic::query()
        .filter(KnowledgeTopic::name.eq("OpenTofu"))
        .get()
        .await?;
    assert_eq!(pending.len(), 1);
    let open_tofu = &pending[0];
    assert_eq!(open_tofu.status, TopicStatus::Pending);
    assert_eq!(catalog.category_name(open_tofu.category_id), Some("Infrastructure"));
    let aliases = KnowledgeTopicAlias::query()
        .filter(KnowledgeTopicAlias::topic_id.eq(open_tofu.id))
        .get()
        .await?;
    assert_eq!(aliases.len(), 1);
    assert_eq!(aliases[0].key, "opentofu");
    assert_eq!(
        db::table("knowledge_topic_pipeline")
            .filter(db::col("topic_id").eq(open_tofu.id))
            .count()
            .await?,
        2
    );

    let alternate = knowledge_job(Some("Platform Engineer"), Some("K8s and Kubernetes required."));
    let (third, third_scan) = evaluated_job(&alternate, "https://example.org/jobs/pending-3").await?;
    let hints = [
        Observation {
            term: "K8s".into(),
            category: "Infrastructure".into(),
            intent: Intent::Required,
            evidence: "K8s and Kubernetes required.".into(),
        },
        Observation {
            term: "Kubernetes".into(),
            category: "Infrastructure".into(),
            intent: Intent::Required,
            evidence: "K8s and Kubernetes required.".into(),
        },
    ];
    knowledge_actions::replace(&Catalog::default(), &third, &third_scan, &alternate, Some(&hints), true).await?;
    let kubernetes = catalog.lookup("Kubernetes").unwrap();
    assert_eq!(pipeline_link_count(third.id).await?, 1);
    let linked = link(&third, kubernetes.id).await?.unwrap();
    assert_eq!(linked.join.intent, "required");

    let docker = catalog.lookup("Docker").unwrap();
    let mut docker_topic = KnowledgeTopic::find_or_fail(docker.id).await?;
    let status = TopicStatus::Dismissed;
    update!(docker_topic { status }).await?;
    let docker_job = knowledge_job(Some("Backend Engineer"), Some("Docker required."));
    let (dismissed, dismissed_scan) = evaluated_job(&docker_job, "https://example.org/jobs/pending-4").await?;
    knowledge_actions::replace(&catalog, &dismissed, &dismissed_scan, &docker_job, Some(&[]), true).await?;
    assert!(link(&dismissed, docker.id).await?.is_none());
    assert!(KnowledgeTopic::find(docker.id).await?.is_some());

    let historical = knowledge_job(
        Some("Backend Engineer"),
        Some("Requirements:\n• Rust required\nLegacy:\n• Docker\nWe migrated away from Angular."),
    );
    let angular_hint = [Observation {
        term: "Angular".into(),
        category: "Frameworks and runtimes".into(),
        intent: Intent::Required,
        evidence: "We migrated away from Angular.".into(),
    }];
    let (skipped, skipped_scan) = evaluated_job(&historical, "https://example.org/jobs/pending-5").await?;
    knowledge_actions::replace(
        &catalog,
        &skipped,
        &skipped_scan,
        &historical,
        Some(&angular_hint),
        true,
    )
    .await?;
    assert!(link(&skipped, catalog.lookup("Rust").unwrap().id).await?.is_some());
    assert!(link(&skipped, docker.id).await?.is_none());
    assert!(
        KnowledgeTopic::query()
            .filter(KnowledgeTopic::name.eq("Angular"))
            .first()
            .await?
            .is_none()
    );
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_replace_stores_bounded_passages_with_context(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let description = "Requirements:\n• C++17 or C# required\n• Rust required\n• Rust required for backend.\n• Rust required for services.\n• Rust required in production.\n• Rust preferred for tooling.\n• Rust required for deployment.";
    let job = knowledge_job(Some("Platform Engineer"), Some(description));
    let (pipeline, scan) = evaluated_job(&job, "https://example.org/jobs/passages").await?;
    knowledge_actions::replace(&catalog, &pipeline, &scan, &job, Some(&[]), true).await?;

    let cpp = catalog.lookup("C++").unwrap();
    let cpp_link = link(&pipeline, cpp.id).await?.unwrap();
    assert_eq!(cpp_link.join.intent, "alternative");
    let cpp_passages: Vec<Passage> = cpp_link
        .join
        .passages
        .iter()
        .cloned()
        .map(serde_json::from_value)
        .collect::<Result<_, _>>()?;
    assert_eq!(cpp_passages.len(), 1);
    let passage = &cpp_passages[0];
    assert_eq!(passage.field, Field::Description);
    assert_eq!(passage.intent, Intent::Alternative);
    assert_eq!(passage.version.as_deref(), Some("17"));
    assert_eq!(passage.excerpt, "C++17 or C# required");
    assert_eq!(
        passage.heading.as_ref().map(|range| &description[range.clone()]),
        Some("Requirements:")
    );
    assert_eq!(
        passage.group.as_ref().map(|range| &description[range.clone()]),
        Some("C++17 or C#")
    );

    let rust = catalog.lookup("Rust").unwrap();
    let rust_link = link(&pipeline, rust.id).await?.unwrap();
    assert_eq!(rust_link.join.intent, "required");
    let rust_passages: Vec<Passage> = rust_link
        .join
        .passages
        .iter()
        .cloned()
        .map(serde_json::from_value)
        .collect::<Result<_, _>>()?;
    assert!(!rust_passages.is_empty());
    assert!(rust_passages.len() <= 5);
    assert!(rust_passages.iter().any(|passage| passage.intent == Intent::Required));
    for passage in &rust_passages {
        assert_eq!(passage.field, Field::Description);
        assert_eq!(&description[passage.span.clone()], passage.excerpt);
    }
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_replace_saves_extraction_metadata_and_observations_independently(
    _app: Application,
) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let mut job = knowledge_job(
        Some("  Backend   Engineer "),
        Some("Rust required. Experience with OpenTofu is a plus."),
    );
    job.company = Some("  Äcme  GmbH ".into());
    let observation = Observation {
        term: "OpenTofu".into(),
        category: "Infrastructure".into(),
        intent: Intent::Preferred,
        evidence: "Experience with OpenTofu is a plus.".into(),
    };
    let (pipeline, scan) = evaluated_job(&job, "https://example.org/jobs/metadata").await?;
    knowledge_actions::replace(
        &catalog,
        &pipeline,
        &scan,
        &job,
        Some(std::slice::from_ref(&observation)),
        true,
    )
    .await?;

    let extraction = extraction_for(pipeline.id).await?.unwrap();
    assert_eq!(extraction.scan_id, scan.id);
    assert_eq!(extraction.fingerprint, fingerprint(&job));
    assert_eq!(extraction.contract, EXTRACTION_CONTRACT);
    assert!(extraction.complete);
    assert_eq!(extraction.company.as_deref(), Some("  Äcme  GmbH "));
    assert_eq!(extraction.company_key.as_deref(), Some("äcme gmbh"));
    assert_eq!(extraction.title.as_deref(), Some("  Backend   Engineer "));
    assert_eq!(extraction.title_key.as_deref(), Some("backend engineer"));
    let stored: Vec<Observation> = serde_json::from_value(extraction.observations.clone().unwrap())?;
    assert_eq!(stored, vec![observation]);

    let partial_job = knowledge_job(Some("Other Engineer"), Some("Rust required."));
    let (partial_pipeline, partial_scan) = evaluated_job(&partial_job, "https://example.org/jobs/incomplete").await?;
    knowledge_actions::replace(&catalog, &partial_pipeline, &partial_scan, &partial_job, None, false).await?;
    let partial = extraction_for(partial_pipeline.id).await?.unwrap();
    assert!(!partial.complete);
    assert!(partial.observations.is_none());
    assert_eq!(partial.company_key.as_deref(), Some("acme"));
    let prepared = prepare(&partial_job).await?;
    assert!(prepared.cached.is_none());
    assert!(matches!(prepared.mode, ScoreMode::Discover(_)));
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_replace_retains_decisions_only_on_current_links(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let rust_id = catalog.lookup("Rust").unwrap().id;
    let docker_id = catalog.lookup("Docker").unwrap().id;
    let job = knowledge_job(Some("Platform Engineer"), Some("Rust and Docker required."));
    let (pipeline, scan) = evaluated_job(&job, "https://example.org/jobs/decisions").await?;
    knowledge_actions::replace(&catalog, &pipeline, &scan, &job, Some(&[]), true).await?;
    let old_extraction_id = extraction_for(pipeline.id).await?.unwrap().id;

    let decision = "required";
    let pipeline_id = pipeline.id;
    let topic_id = rust_id;
    db::query!(
        "UPDATE knowledge_topic_pipeline SET decision = {decision} WHERE pipeline_id = {pipeline_id} AND topic_id = {topic_id}"
    )
    .update()
    .await?;
    let decision = "excluded";
    let topic_id = docker_id;
    db::query!(
        "UPDATE knowledge_topic_pipeline SET decision = {decision} WHERE pipeline_id = {pipeline_id} AND topic_id = {topic_id}"
    )
    .update()
    .await?;

    knowledge_actions::replace(&catalog, &pipeline, &scan, &job, Some(&[]), true).await?;
    let next_extraction = extraction_for(pipeline.id).await?.unwrap();
    assert_ne!(next_extraction.id, old_extraction_id);
    let rust_link = link(&pipeline, rust_id).await?.unwrap();
    assert_eq!(rust_link.join.extraction_id, next_extraction.id);
    assert_eq!(rust_link.join.decision.as_deref(), Some("required"));
    let docker_link = link(&pipeline, docker_id).await?.unwrap();
    assert_eq!(docker_link.join.decision.as_deref(), Some("excluded"));
    assert_eq!(pipeline_link_count(pipeline.id).await?, 2);

    let zero_job = knowledge_job(Some("Platform Engineer"), Some("We build reliable tools for teams."));
    let mut row = Pipeline::find_or_fail(pipeline.id).await?;
    let payload = Some(serde_json::to_value(&zero_job)?);
    update!(row { payload }).await?;
    knowledge_actions::replace(&catalog, &pipeline, &scan, &zero_job, Some(&[]), true).await?;
    assert_eq!(pipeline_link_count(pipeline.id).await?, 0);
    assert!(KnowledgeTopic::find(rust_id).await?.is_some());
    assert!(KnowledgeTopic::find(docker_id).await?.is_some());
    let zero_extraction = extraction_for(pipeline.id).await?.unwrap();
    assert!(zero_extraction.complete);
    assert_eq!(zero_extraction.observations, Some(json!([])));
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_replace_does_not_suggest_unseen_mentions(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let benefits = knowledge_job(
        Some("Platform Engineer"),
        Some("Benefits:\n• Free yoga\n• Kubernetes training budget"),
    );
    let (pipeline, scan) = evaluated_job(&benefits, "https://example.org/jobs/mention-benefits").await?;
    let observations = [Observation {
        term: "Free yoga".into(),
        category: "Other".into(),
        intent: Intent::Mention,
        evidence: "Free yoga".into(),
    }];
    knowledge_actions::replace(&catalog, &pipeline, &scan, &benefits, Some(&observations), true).await?;
    assert!(
        KnowledgeTopic::query()
            .filter(KnowledgeTopic::name.eq("Free yoga"))
            .first()
            .await?
            .is_none()
    );
    assert!(
        KnowledgeTopicAlias::first_where(KnowledgeTopicAlias::key.eq("free yoga"))
            .await?
            .is_none()
    );
    let kubernetes = catalog.lookup("Kubernetes").unwrap();
    let kubernetes_link = link(&pipeline, kubernetes.id).await?.unwrap();
    assert_eq!(kubernetes_link.join.intent, "mention");
    assert_eq!(pipeline_link_count(pipeline.id).await?, 1);

    let title_only = knowledge_job(Some("OpenTofu Engineer"), Some("Build reliable tools."));
    let (title_pipeline, title_scan) = evaluated_job(&title_only, "https://example.org/jobs/mention-title").await?;
    let title_observation = [Observation {
        term: "OpenTofu".into(),
        category: "Infrastructure".into(),
        intent: Intent::Mention,
        evidence: "OpenTofu".into(),
    }];
    knowledge_actions::replace(
        &catalog,
        &title_pipeline,
        &title_scan,
        &title_only,
        Some(&title_observation),
        true,
    )
    .await?;
    assert!(
        KnowledgeTopic::query()
            .filter(KnowledgeTopic::name.eq("OpenTofu"))
            .first()
            .await?
            .is_none()
    );
    assert_eq!(pipeline_link_count(title_pipeline.id).await?, 0);
    Ok(())
}

#[test]
fn knowledge_passage_rules_share_dedupe_selection_and_intent() {
    let passage = |span: std::ops::Range<usize>, excerpt: &str, intent: Intent| Passage {
        field: Field::Description,
        excerpt: excerpt.to_string(),
        span,
        intent,
        heading: None,
        version: None,
        group: None,
    };

    let mut passages = vec![passage(0..4, "Rust required", Intent::Required)];
    push_passage(&mut passages, passage(0..4, "different excerpt", Intent::Required));
    assert_eq!(passages.len(), 1);
    push_passage(&mut passages, passage(5..9, "Preferred Rust", Intent::Preferred));
    assert_eq!(passages.len(), 2);
    assert_eq!(aggregate_intent(&passages), Intent::Required);

    let conflicting = [
        passage(0..5, "Rust", Intent::Required),
        passage(6..11, "RUST", Intent::Excluded),
    ];
    assert_eq!(aggregate_intent(&conflicting), Intent::Review);

    let many = vec![
        passage(0..1, "preferred", Intent::Preferred),
        passage(1..2, "required-a", Intent::Required),
        passage(2..3, "required-b", Intent::Required),
        passage(3..4, "alternative", Intent::Alternative),
        passage(4..5, "responsibility", Intent::Responsibility),
        passage(5..6, "mention", Intent::Mention),
        passage(6..7, "excluded", Intent::Excluded),
    ];
    let selected = select_passages(many, Intent::Required);
    assert_eq!(selected.len(), 5);
    assert!(selected.iter().any(|p| p.excerpt == "required-a"));
    assert!(selected.iter().any(|p| p.excerpt == "preferred"));
}

#[laravel::test(app = sqlite)]
async fn knowledge_replace_validates_pipeline_scan_and_saved_job(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let job = knowledge_job(Some("Platform Engineer"), Some("Rust required."));
    let (pipeline, scan) = evaluated_job(&job, "https://example.org/jobs/validated").await?;
    let other_job = knowledge_job(Some("Backend Engineer"), Some("Docker required."));
    let (_other_pipeline, other_scan) = evaluated_job(&other_job, "https://example.org/jobs/other").await?;

    assert!(
        knowledge_actions::replace(&catalog, &pipeline, &other_scan, &job, Some(&[]), true)
            .await
            .is_err()
    );
    assert!(
        knowledge_actions::replace(&catalog, &pipeline, &scan, &other_job, Some(&[]), true)
            .await
            .is_err()
    );

    let mut row = Pipeline::find_or_fail(pipeline.id).await?;
    let status = PipelineStatus::Fetched;
    update!(row { status }).await?;
    assert!(
        knowledge_actions::replace(&catalog, &pipeline, &scan, &job, Some(&[]), true)
            .await
            .is_err()
    );
    assert!(extraction_for(pipeline.id).await?.is_none());

    let mut row = Pipeline::find_or_fail(pipeline.id).await?;
    let status = PipelineStatus::Evaluated;
    update!(row { status }).await?;
    let stored_scan = Scan::find_or_fail(scan.id).await?;
    stored_scan.delete().await?;
    assert!(
        knowledge_actions::replace(&catalog, &pipeline, &scan, &job, Some(&[]), true)
            .await
            .is_err()
    );
    assert!(extraction_for(pipeline.id).await?.is_none());
    Ok(())
}

#[laravel::test]
async fn knowledge_postgres_disabled(_app: Application) -> laravel::Result<()> {
    if app::testing::postgres_url().is_none() {
        return Ok(());
    }
    assert!(!enabled()?);
    let job = knowledge_job(None, Some("Rust required."));
    let (pipeline, scan) = evaluated_job(&job, "https://example.org/disabled").await?;
    knowledge_actions::replace(&Catalog::default(), &pipeline, &scan, &job, None, false).await?;
    let vault_table_count: i64 = db::query!(
        "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = current_schema() AND starts_with(table_name, 'knowledge_')"
    )
    .scalar()
    .await?
    .unwrap();
    assert_eq!(vault_table_count, 0);
    let managed_table_count: i64 = db::query!(
        "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = current_schema() \
         AND table_name IN ('knowledge_categories', 'knowledge_catalog_state')"
    )
    .scalar()
    .await?
    .unwrap();
    assert_eq!(managed_table_count, 0);
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_scan_history_batches(_app: Application) -> laravel::Result<()> {
    let http = client::fake();
    let mut excluded = Vec::new();
    for (index, status) in [PipelineStatus::Fetched, PipelineStatus::Skipped, PipelineStatus::Failed]
        .into_iter()
        .enumerate()
    {
        let url = format!("https://example.org/jobs/excluded-{index}");
        let (pipeline, _) =
            evaluated_job(&knowledge_job(Some("Platform Engineer"), Some("Rust required.")), &url).await?;
        let mut row = Pipeline::find_or_fail(pipeline.id).await?;
        update!(row { status }).await?;
        excluded.push(pipeline.id);
    }

    let missing_scan = create!(Pipeline {
        url: "https://example.org/jobs/missing-scan",
        original_url: "https://example.org/jobs/missing-scan",
        status: PipelineStatus::Evaluated,
        payload: Some(serde_json::to_value(knowledge_job(
            Some("Platform Engineer"),
            Some("Rust required."),
        ))?),
    })
    .await?;
    let (existing_pipeline, existing_scan) = evaluated_job(
        &knowledge_job(Some("Platform Engineer"), Some("Rust required.")),
        "https://example.org/jobs/already-indexed",
    )
    .await?;
    let existing = create!(KnowledgeExtraction {
        pipeline_id: existing_pipeline.id,
        scan_id: existing_scan.id,
        fingerprint: "existing",
        contract: EXTRACTION_CONTRACT,
        observations: None::<serde_json::Value>,
        complete: false,
    })
    .await?;

    let mut empty_pipeline_id = None;
    let mut eligible_ids = Vec::new();
    for index in 0..101 {
        let url = format!("https://example.org/jobs/history-{index}");
        let job = if index == 50 {
            let job = knowledge_job(None, None);
            empty_pipeline_id = Some((url.clone(), job.clone()));
            job
        } else {
            knowledge_job(Some("Platform Engineer"), Some("Rust required."))
        };
        let (pipeline, _) = evaluated_job(&job, &url).await?;
        eligible_ids.push(pipeline.id);
    }

    assert_eq!(
        [
            knowledge_actions::index_batch().await?,
            knowledge_actions::index_batch().await?,
            knowledge_actions::index_batch().await?,
        ],
        [100, 1, 0]
    );
    http.assert_sent_count(0);

    let mut indexed = 0;
    for id in &eligible_ids {
        if extraction_for(*id).await?.is_some() {
            indexed += 1;
        }
    }
    assert_eq!(indexed, 101);
    for id in excluded {
        assert!(extraction_for(id).await?.is_none());
        assert_eq!(pipeline_link_count(id).await?, 0);
    }
    assert!(extraction_for(missing_scan.id).await?.is_none());
    assert_eq!(pipeline_link_count(missing_scan.id).await?, 0);
    let unchanged = extraction_for(existing_pipeline.id).await?.unwrap();
    assert_eq!(unchanged.id, existing.id);
    assert_eq!(unchanged.contract, EXTRACTION_CONTRACT);

    let (empty_url, empty_job) = empty_pipeline_id.unwrap();
    let empty_pipeline = Pipeline::first_where(Pipeline::url.eq(empty_url.as_str()))
        .await?
        .unwrap();
    let empty_extraction = extraction_for(empty_pipeline.id).await?.unwrap();
    assert!(!empty_extraction.complete);
    assert!(empty_extraction.observations.is_none());
    assert_eq!(empty_extraction.fingerprint, fingerprint(&empty_job));
    assert_eq!(pipeline_link_count(empty_pipeline.id).await?, 0);
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_category_defaults(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    for (term, hint, expected) in [
        ("pHp", "Infrastructure", "Languages"),
        ("TypeScript", "Other", "Languages"),
        ("Ruby", "Other", "Languages"),
        ("Swift", "Other", "Languages"),
        ("Kotlin", "Other", "Languages"),
        ("Database   architecture", "Other", "Databases"),
        ("PHP tools", "infrastructure", "Infrastructure"),
        ("PHP tools", "Bogus", "Other"),
    ] {
        let evidence = format!("{term} required.");
        let job = knowledge_job(None, Some(&evidence));
        let hints = [Observation {
            term: term.into(),
            category: hint.into(),
            intent: Intent::Required,
            evidence,
        }];
        let findings = classify(&catalog, &job, &hints);
        assert_eq!(finding(&findings, term).unwrap().category, expected, "{term}");
    }
    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_category_review_and_rescan(app: Application) -> laravel::Result<()> {
    let http = client::fake();
    let admin = User::factory().admin().create().await?;
    let job = knowledge_job(None, Some("PHP required."));
    let requirements = vec![RequirementMatch {
        requirement: "PHP".into(),
        importance: Importance::Critical,
        matched: Match::Strong,
        evidence: "PHP required.".into(),
    }];
    let (pipeline, scan) = evaluated_job_with_requirements(&job, "https://example.org/jobs/php", requirements).await?;
    assert_eq!(knowledge_actions::index_batch().await?, 1);
    let catalog = Catalog::load().await?;
    let php = catalog.lookup("php").unwrap();
    assert_eq!(php.status, TopicStatus::Pending);
    assert_eq!(catalog.category_name(php.category_id), Some("Languages"));
    let suggestion = format!("/admin/knowledge-vault/suggestions/{}", php.id);
    let topic = format!("/admin/knowledge-vault/topics/{}", php.id);
    app.patch(&topic)
        .acting_as(&admin)
        .json(json!({"category":"Other"}))
        .await
        .assert_status(404);
    for category in ["Invalid", ""] {
        app.patch(&suggestion)
            .acting_as(&admin)
            .json(json!({"action":"accept","category":category}))
            .await
            .assert_status(422)
            .assert_invalid(&["category"]);
    }
    for category in ["Infrastructure", "Languages"] {
        app.patch(&suggestion)
            .acting_as(&admin)
            .form([("action", "accept"), ("category", category)])
            .await
            .assert_redirect();
        let saved = KnowledgeTopic::find_or_fail(php.id).await?;
        assert_eq!(saved.status, TopicStatus::Accepted);
        assert_eq!(
            Catalog::load().await?.category_name(saved.category_id),
            Some("Infrastructure")
        );
    }
    for body in [json!({}), json!({"category":"Invalid"})] {
        app.patch(&topic)
            .acting_as(&admin)
            .json(body)
            .await
            .assert_status(422)
            .assert_invalid(&["category"]);
    }
    app.patch(&topic)
        .acting_as(&admin)
        .from(&format!("{topic}?category=Infrastructure"))
        .form([("category", "Other")])
        .await
        .assert_redirect_to(&topic);
    app.get(&topic)
        .acting_as(&admin)
        .await
        .assert_inertia()
        .has_count("categories", 7)
        .equals("topic.category", "Other")
        .equals("topic.counts.postings", 1);
    let hints = [Observation {
        term: "PHP".into(),
        category: "Languages".into(),
        intent: Intent::Required,
        evidence: "PHP required.".into(),
    }];
    knowledge_actions::replace(&catalog, &pipeline, &scan, &job, Some(&hints), true).await?;
    let refreshed = Catalog::load().await?;
    assert_eq!(refreshed.lookup("php").unwrap().id, php.id);
    assert_eq!(
        refreshed
            .lookup("php")
            .and_then(|topic| refreshed.category_name(topic.category_id)),
        Some("Other")
    );
    assert!(link(&pipeline, php.id).await?.is_some());
    http.assert_sent_count(0);
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_scan_history_local_hints(_app: Application) -> laravel::Result<()> {
    let http = client::fake();
    let catalog = Catalog::load().await?;
    let job = knowledge_job(
        Some("Platform Engineer"),
        Some("OpenTofu is a plus. Terraform required. Offer training budget. Node.js/Express required."),
    );
    let requirements = vec![
        RequirementMatch {
            requirement: "Node.js/Express".into(),
            importance: Importance::Critical,
            matched: Match::Strong,
            evidence: String::new(),
        },
        RequirementMatch {
            requirement: "OpenTofu".into(),
            importance: Importance::Critical,
            matched: Match::Strong,
            evidence: "Rust required.".into(),
        },
        RequirementMatch {
            requirement: "Docker".into(),
            importance: Importance::Critical,
            matched: Match::Strong,
            evidence: "Offer training budget.".into(),
        },
        RequirementMatch {
            requirement: "Terraform".into(),
            importance: Importance::LowSignal,
            matched: Match::Missing,
            evidence: "OpenTofu is a plus.".into(),
        },
    ];
    let (pipeline, _) =
        evaluated_job_with_requirements(&job, "https://example.org/jobs/local-hints", requirements).await?;
    let empty = knowledge_job(None, None);
    let empty_requirements = vec![RequirementMatch {
        requirement: "Rust".into(),
        importance: Importance::Critical,
        matched: Match::Strong,
        evidence: "Rust required.".into(),
    }];
    let (empty_pipeline, _) =
        evaluated_job_with_requirements(&empty, "https://example.org/jobs/local-hints-empty", empty_requirements)
            .await?;

    assert_eq!(knowledge_actions::index_batch().await?, 2);
    assert_eq!(knowledge_actions::index_batch().await?, 0);
    http.assert_sent_count(0);

    let extraction = extraction_for(pipeline.id).await?.unwrap();
    assert!(!extraction.complete);
    assert!(extraction.observations.is_none());
    let open_tofu = KnowledgeTopic::first_where(KnowledgeTopic::name.eq("OpenTofu"))
        .await?
        .expect("OpenTofu suggestion");
    assert_eq!(open_tofu.status, TopicStatus::Pending);
    let open_link = pipeline.topics().joined().find(open_tofu.id).await?.unwrap();
    assert_eq!(open_link.join.intent, "preferred");
    let terraform = KnowledgeTopic::first_where(KnowledgeTopic::name.eq("Terraform"))
        .await?
        .expect("Terraform suggestion");
    let terraform_link = pipeline.topics().joined().find(terraform.id).await?.unwrap();
    assert_eq!(terraform_link.join.intent, "required");
    let docker = catalog.lookup("Docker").unwrap();
    assert!(pipeline.topics().joined().find(docker.id).await?.is_none());
    let rust = catalog.lookup("Rust").unwrap();
    assert!(pipeline.topics().joined().find(rust.id).await?.is_none());
    let node = catalog.lookup("Node.js").unwrap();
    assert!(pipeline.topics().joined().find(node.id).await?.is_some());
    assert_eq!(pipeline_link_count(pipeline.id).await?, 3);

    let empty_extraction = extraction_for(empty_pipeline.id).await?.unwrap();
    assert!(!empty_extraction.complete);
    assert!(empty_extraction.observations.is_none());
    assert_eq!(pipeline_link_count(empty_pipeline.id).await?, 0);
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_scan_history_reuses_observations(_app: Application) -> laravel::Result<()> {
    let job = knowledge_job(Some("Platform Engineer"), Some("Experience with OpenTofu is a plus."));
    let (pipeline, scan) = evaluated_job(&job, "https://example.org/jobs/history-reuse").await?;
    let observations = vec![Observation {
        term: "OpenTofu".into(),
        category: "Infrastructure".into(),
        intent: Intent::Preferred,
        evidence: "Experience with OpenTofu is a plus.".into(),
    }];
    let old = create!(KnowledgeExtraction {
        pipeline_id: pipeline.id,
        scan_id: scan.id,
        fingerprint: "old-contract",
        contract: EXTRACTION_CONTRACT - 1,
        observations: Some(serde_json::to_value(&observations)?),
        complete: true,
    })
    .await?;

    assert_eq!(knowledge_actions::index_batch().await?, 1);
    assert_eq!(knowledge_actions::index_batch().await?, 0);
    let extraction = extraction_for(pipeline.id).await?.unwrap();
    assert_ne!(extraction.id, old.id);
    assert_eq!(extraction.contract, EXTRACTION_CONTRACT);
    assert_eq!(extraction.scan_id, scan.id);
    assert!(extraction.complete);
    let stored: Vec<Observation> = serde_json::from_value(extraction.observations.clone().unwrap())?;
    assert_eq!(stored, observations);
    let prepared = prepare(&job).await?;
    assert_eq!(prepared.cached, Some(observations));
    assert!(matches!(prepared.mode, ScoreMode::Standard));
    let open_tofu = KnowledgeTopic::first_where(KnowledgeTopic::name.eq("OpenTofu"))
        .await?
        .expect("reused OpenTofu suggestion");
    let link = pipeline.topics().joined().find(open_tofu.id).await?.unwrap();
    assert_eq!(link.join.intent, "preferred");
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_scan_history_unreadable_fails_safely(_app: Application) -> laravel::Result<()> {
    let job = knowledge_job(Some("Platform Engineer"), Some("Rust required."));
    let (pipeline, scan) = evaluated_job(&job, "https://example.org/jobs/history-unreadable").await?;

    let corrupt_payload = r#"{"title":"SECRET_JOB_TEXT"}"#;
    let pipeline_id = pipeline.id;
    db::query!("UPDATE pipelines SET payload = {corrupt_payload} WHERE id = {pipeline_id}")
        .update()
        .await?;
    let error = knowledge_actions::index_batch().await.unwrap_err();
    let message = error.to_string();
    assert!(message.to_lowercase().contains("retry"), "message: {message}");
    assert!(!message.contains("SECRET_JOB_TEXT"));
    assert!(extraction_for(pipeline.id).await?.is_none());

    let mut row = Pipeline::find_or_fail(pipeline.id).await?;
    let payload = Some(serde_json::to_value(&job)?);
    update!(row { payload }).await?;
    let corrupt_scan = "not json SECRET_SCAN_TEXT";
    let scan_id = scan.id;
    db::query!("UPDATE scans SET evaluation = {corrupt_scan} WHERE id = {scan_id}")
        .update()
        .await?;
    let error = knowledge_actions::index_batch().await.unwrap_err();
    let message = error.to_string();
    assert!(message.to_lowercase().contains("retry"), "message: {message}");
    assert!(!message.contains("SECRET_SCAN_TEXT"));
    assert!(extraction_for(pipeline.id).await?.is_none());
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_scan_history_validates_reused_observations(_app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let invalid_job = knowledge_job(Some("Platform Engineer"), Some("We build reliable tools."));
    let (invalid_pipeline, invalid_scan) =
        evaluated_job(&invalid_job, "https://example.org/jobs/reuse-invalid").await?;
    let invalid_observation = Observation {
        term: "Docker".into(),
        category: "Infrastructure".into(),
        intent: Intent::Preferred,
        evidence: "Docker preferred.".into(),
    };
    create!(KnowledgeExtraction {
        pipeline_id: invalid_pipeline.id,
        scan_id: invalid_scan.id,
        fingerprint: "old-invalid",
        contract: EXTRACTION_CONTRACT - 1,
        observations: Some(serde_json::to_value(vec![invalid_observation])?),
        complete: true,
    })
    .await?;

    let mixed_job = knowledge_job(
        Some("Backend Engineer"),
        Some("Rust required. We build reliable tools."),
    );
    let (mixed_pipeline, mixed_scan) = evaluated_job(&mixed_job, "https://example.org/jobs/reuse-mixed").await?;
    let valid_observation = Observation {
        term: "Rust".into(),
        category: "Languages".into(),
        intent: Intent::Required,
        evidence: "Rust required.".into(),
    };
    let mixed_invalid = Observation {
        term: "Docker".into(),
        category: "Infrastructure".into(),
        intent: Intent::Preferred,
        evidence: "Docker preferred.".into(),
    };
    create!(KnowledgeExtraction {
        pipeline_id: mixed_pipeline.id,
        scan_id: mixed_scan.id,
        fingerprint: "old-mixed",
        contract: EXTRACTION_CONTRACT - 1,
        observations: Some(serde_json::to_value(vec![valid_observation.clone(), mixed_invalid])?),
        complete: true,
    })
    .await?;

    assert_eq!(knowledge_actions::index_batch().await?, 2);
    assert_eq!(knowledge_actions::index_batch().await?, 0);

    let invalid = extraction_for(invalid_pipeline.id).await?.unwrap();
    assert!(!invalid.complete);
    let stored: Vec<Observation> = serde_json::from_value(invalid.observations.clone().unwrap())?;
    assert!(stored.is_empty());
    let docker = catalog.lookup("Docker").unwrap();
    assert!(invalid_pipeline.topics().joined().find(docker.id).await?.is_none());
    assert!(prepare(&invalid_job).await?.cached.is_none());

    let mixed = extraction_for(mixed_pipeline.id).await?.unwrap();
    assert!(!mixed.complete);
    let stored: Vec<Observation> = serde_json::from_value(mixed.observations.clone().unwrap())?;
    assert_eq!(stored, vec![valid_observation]);
    let rust = catalog.lookup("Rust").unwrap();
    let rust_link = mixed_pipeline.topics().joined().find(rust.id).await?.unwrap();
    assert_eq!(rust_link.join.intent, "required");
    assert!(mixed_pipeline.topics().joined().find(docker.id).await?.is_none());
    assert!(prepare(&mixed_job).await?.cached.is_none());
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_scan_history_indexes_null_payloads_once(_app: Application) -> laravel::Result<()> {
    let job = knowledge_job(None, None);
    let (null_pipeline, _) = evaluated_job(&job, "https://example.org/jobs/null-payload").await?;
    let null_id = null_pipeline.id;
    db::query!("UPDATE pipelines SET payload = NULL WHERE id = {null_id}")
        .update()
        .await?;

    let (json_null_pipeline, _) = evaluated_job(&job, "https://example.org/jobs/json-null-payload").await?;
    let json_null_id = json_null_pipeline.id;
    db::query!("UPDATE pipelines SET payload = 'null' WHERE id = {json_null_id}")
        .update()
        .await?;

    assert_eq!(knowledge_actions::index_batch().await?, 2);
    assert_eq!(knowledge_actions::index_batch().await?, 0);

    for pipeline in [null_pipeline, json_null_pipeline] {
        let extraction = extraction_for(pipeline.id).await?.expect("empty posting indexed once");
        assert_eq!(extraction.contract, EXTRACTION_CONTRACT);
        assert!(!extraction.complete);
        assert!(extraction.observations.is_none());
        assert_eq!(extraction.fingerprint, fingerprint(&job));
        assert_eq!(pipeline_link_count(pipeline.id).await?, 0);
    }
    Ok(())
}

#[cfg(not(feature = "standalone"))]
async fn reindex_state() -> laravel::Result<(i64, i64, Option<i64>, Option<i64>, i64)> {
    db::table("knowledge_catalog_state")
        .filter(db::col("id").eq(1))
        .select(["run_id", "after_id", "through_id", "run_revision", "revision"])
        .first::<(i64, i64, Option<i64>, Option<i64>, i64)>()
        .await?
        .ok_or_else(|| laravel::Error::new(500, std::io::Error::other("missing catalog state")))
}

#[cfg(not(feature = "standalone"))]
async fn logical_links() -> laravel::Result<Vec<(i64, i64, String, String, Option<String>, i64)>> {
    db::table("knowledge_topic_pipeline")
        .select(["pipeline_id", "topic_id", "intent", "passages", "decision", "matched"])
        .order_by(db::col("pipeline_id").asc())
        .order_by(db::col("topic_id").asc())
        .get()
        .await
}

#[cfg(not(feature = "standalone"))]
async fn scan_scores() -> laravel::Result<Vec<(i64, i64, f64, String, String)>> {
    db::table("scans")
        .select(["id", "pipeline_id", "score", "decision", "summary"])
        .order_by(db::col("id").asc())
        .get()
        .await
}

#[cfg(not(feature = "standalone"))]
async fn create_vault_subject(
    app: &Application,
    admin: &User,
    name: &str,
    aliases: &[&str],
    require_review: bool,
) -> laravel::Result<KnowledgeTopic> {
    let revision = archive_catalog_revision().await?;
    let category_id = category_id("Other").await;
    app.post("/admin/knowledge-vault/subjects")
        .acting_as(admin)
        .json(json!({
            "name": name,
            "category_id": category_id,
            "aliases": aliases,
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": require_review,
            "revision": revision,
        }))
        .await
        .assert_redirect();
    KnowledgeTopic::first_where(KnowledgeTopic::name.eq(name))
        .await?
        .ok_or_else(|| laravel::Error::new(500, std::io::Error::other("created subject missing")))
}

#[cfg(not(feature = "standalone"))]
async fn save_vault_subject(
    app: &Application,
    admin: &User,
    subject: &KnowledgeTopic,
    aliases: &[&str],
    require_review: bool,
) -> laravel::Result<()> {
    let revision = archive_catalog_revision().await?;
    app.patch(format!("/admin/knowledge-vault/subjects/{}", subject.id))
        .acting_as(admin)
        .json(json!({
            "name": subject.name,
            "category_id": subject.category_id,
            "aliases": aliases,
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": require_review,
            "revision": revision,
        }))
        .await
        .assert_redirect();
    Ok(())
}

#[cfg(not(feature = "standalone"))]
async fn resolve_vault_decision(
    app: &Application,
    admin: &User,
    topic_id: i64,
    pipeline_id: i64,
    decision: &str,
) -> laravel::Result<()> {
    let extraction = extraction_for(pipeline_id)
        .await?
        .ok_or_else(|| laravel::Error::new(500, std::io::Error::other("missing extraction")))?;
    app.patch(format!(
        "/admin/knowledge-vault/topics/{topic_id}/matches/{pipeline_id}"
    ))
    .acting_as(admin)
    .json(json!({"extraction_id": extraction.id, "decision": decision}))
    .await
    .assert_redirect();
    Ok(())
}

#[cfg(not(feature = "standalone"))]
async fn finish_reindex_run(run_id: i64) -> laravel::Result<usize> {
    let mut total = 0;
    for _ in 0..16 {
        let (_, after_id, through_id, _, _) = reindex_state().await?;
        let Some(through_id) = through_id else {
            return Ok(total);
        };
        if after_id >= through_id {
            return Ok(total);
        }
        total += knowledge_actions::reindex_batch(run_id, after_id).await?;
    }
    Err(laravel::Error::new(
        500,
        std::io::Error::other("reindex did not finish in bounded batches"),
    ))
}

#[cfg(not(feature = "standalone"))]
async fn new_test_scan(
    pipeline: &Pipeline,
    requirements: Vec<RequirementMatch>,
    score: f64,
    decision: Decision,
) -> laravel::Result<Scan> {
    let cv = Cv::query().first_or_fail().await?;
    let evaluation = Evaluation {
        score,
        decision,
        archetype: "ai".into(),
        confidence: Confidence::High,
        summary: "Replaced fit".into(),
        dimensions: vec![],
        strengths: vec![],
        gaps: vec![],
        red_flags: vec![],
        requirements,
        next_action: "Apply.".into(),
    };
    create!(Scan {
        pipeline_id: pipeline.id,
        cv_id: cv.id,
        score,
        decision,
        archetype: "ai",
        confidence: Confidence::High,
        summary: "Replaced fit",
        evaluation: db::Json(evaluation),
        model: "test/model",
        evaluated_at: laravel::now(),
    })
    .await
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_management_reindex(app: Application) -> laravel::Result<()> {
    let http = client::fake();
    let admin = User::factory().admin().create().await?;
    let initial_revision = archive_catalog_revision().await?;

    // An empty eligible range completes immediately and allows a new start.
    knowledge_actions::start_reindex(initial_revision).await?;
    assert_eq!(
        reindex_state().await?,
        (1, 0, None, Some(initial_revision), initial_revision)
    );
    knowledge_actions::start_reindex(initial_revision).await?;
    assert_eq!(reindex_state().await?.0, 2);

    let ai = create_vault_subject(&app, &admin, "Artificial Intelligence", &["AI"], true).await?;
    let data_tools = create_vault_subject(&app, &admin, "Data Tools", &[], false).await?;
    let dormant = create_vault_subject(&app, &admin, "Dormant Tech", &["Dormant Term"], true).await?;
    let title_subject = create_vault_subject(&app, &admin, "Title Tech", &["Title Term"], true).await?;
    let archived = create_vault_subject(&app, &admin, "Archived Subject", &["Archived Term"], true).await?;

    let mut pipelines = Vec::new();
    for index in 0..101 {
        let url = format!("https://example.org/jobs/reindex-{index}");
        let (job, requirements) = match index {
            0 => (
                knowledge_job(Some("Platform Engineer"), Some("AI and Machine Intelligence required.")),
                vec![],
            ),
            1 => (
                knowledge_job(Some("Platform Engineer"), Some("Dormant Term required.")),
                vec![],
            ),
            2 => (knowledge_job(Some("Engineer"), Some("Title Term required.")), vec![]),
            3 | 4 => (
                knowledge_job(Some("Platform Engineer"), Some("Archived Term required.")),
                vec![],
            ),
            5 => (
                knowledge_job(Some("Platform Engineer"), Some("Terraform is a plus. Rust required.")),
                vec![RequirementMatch {
                    requirement: "Terraform".into(),
                    importance: Importance::Critical,
                    matched: Match::Strong,
                    evidence: "Terraform is a plus.".into(),
                }],
            ),
            6 => (
                knowledge_job(Some("Platform Engineer"), Some("OpenTofu is a plus.")),
                vec![RequirementMatch {
                    requirement: "OpenTofu".into(),
                    importance: Importance::Critical,
                    matched: Match::Strong,
                    evidence: "OpenTofu is a plus.".into(),
                }],
            ),
            7 => (
                knowledge_job(Some("Platform Engineer"), Some("Spark required.")),
                vec![],
            ),
            _ => (knowledge_job(Some("Platform Engineer"), Some("Rust required.")), vec![]),
        };
        let (pipeline, scan) = evaluated_job_with_requirements(&job, &url, requirements).await?;
        match index {
            5 => {
                let catalog = Catalog::load().await?;
                knowledge_actions::replace(&catalog, &pipeline, &scan, &job, Some(&[]), true).await?;
            }
            6 => {
                let catalog = Catalog::load().await?;
                knowledge_actions::replace(&catalog, &pipeline, &scan, &job, None, false).await?;
            }
            _ => {}
        }
        pipelines.push(pipeline);
    }

    let initial_indexed = knowledge_actions::index_batch().await?;
    assert_eq!(initial_indexed, 99);

    resolve_vault_decision(&app, &admin, ai.id, pipelines[0].id, "excluded").await?;
    resolve_vault_decision(&app, &admin, dormant.id, pipelines[1].id, "excluded").await?;
    resolve_vault_decision(&app, &admin, title_subject.id, pipelines[2].id, "excluded").await?;
    resolve_vault_decision(&app, &admin, archived.id, pipelines[3].id, "excluded").await?;

    // Catalog edits require an explicit reindex; the exclusions follow their subject IDs.
    save_vault_subject(&app, &admin, &ai, &["AI", "Machine Intelligence"], true).await?;
    save_vault_subject(&app, &admin, &dormant, &[], true).await?;
    save_vault_subject(&app, &admin, &data_tools, &["Spark"], false).await?;

    let changed_title_job = knowledge_job(Some("Title Term Engineer"), Some("Title Term required."));
    let title_id = pipelines[2].id;
    db::table("pipelines")
        .filter(db::col("id").eq(title_id))
        .update(laravel::db::values! {
            payload: Some(serde_json::to_value(&changed_title_job)?),
        })
        .await?;

    let revision = archive_catalog_revision().await?;
    app.post(format!("/admin/knowledge-vault/archives/subject/{}", archived.id))
        .acting_as(&admin)
        .json(json!({"revision": revision}))
        .await
        .assert_redirect();
    let archived_second_id = pipelines[4].id;
    db::table("knowledge_topic_pipeline")
        .filter(db::col("pipeline_id").eq(archived_second_id))
        .delete()
        .await?;

    let ineligible_job = knowledge_job(Some("Platform Engineer"), Some("Rust required."));
    let mut ineligible_ids = Vec::new();
    for (index, status) in [PipelineStatus::Fetched, PipelineStatus::Skipped, PipelineStatus::Failed]
        .into_iter()
        .enumerate()
    {
        let url = format!("https://example.org/jobs/reindex-ineligible-{index}");
        let (pipeline, _) = evaluated_job(&ineligible_job, &url).await?;
        let mut row = Pipeline::find_or_fail(pipeline.id).await?;
        update!(row { status }).await?;
        ineligible_ids.push(pipeline.id);
    }
    let missing_scan_url = "https://example.org/jobs/reindex-missing-scan";
    let missing_scan = create!(Pipeline {
        url: missing_scan_url,
        original_url: missing_scan_url,
        status: PipelineStatus::Evaluated,
        payload: Some(serde_json::to_value(&ineligible_job)?),
    })
    .await?;

    assert_eq!(knowledge_actions::index_batch().await?, 0);

    let revision = archive_catalog_revision().await?;
    knowledge_actions::start_reindex(revision).await?;
    let (run_id, started_after, through_id, run_revision, state_revision) = reindex_state().await?;
    assert_eq!(started_after, 0);
    assert_eq!(run_revision, Some(revision));
    assert_eq!(state_revision, revision);
    let through_id = through_id.expect("captured upper ID");
    assert_eq!(through_id, pipelines[100].id);
    assert!(knowledge_actions::start_reindex(revision).await.is_err());
    assert_eq!(reindex_state().await?.0, run_id);

    let settings = app
        .get("/admin/knowledge-vault/settings?section=categories")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let reindex_prop = &settings.page().props["reindex"];
    assert_eq!(reindex_prop["run_id"], json!(run_id));
    assert_eq!(reindex_prop["after_id"], json!(0));
    assert_eq!(reindex_prop["through_id"], json!(through_id));
    assert_eq!(reindex_prop["remaining"], json!(101));
    assert_eq!(reindex_prop["stale"], json!(false));

    let above_job = knowledge_job(Some("Above Engineer"), Some("Rust required."));
    let (above_pipeline, _) = evaluated_job(&above_job, "https://example.org/jobs/reindex-above").await?;
    assert!(above_pipeline.id > through_id);
    let scores_before = scan_scores().await?;

    let first = knowledge_actions::reindex_batch(run_id, started_after).await?;
    let (_, first_cursor, _, _, _) = reindex_state().await?;
    assert_eq!(first_cursor, pipelines[99].id);
    let resumed = knowledge_actions::reindex_batch(run_id, first_cursor).await?;
    assert_eq!((first, resumed), (100, 1));
    let finished_state = reindex_state().await?;
    assert_eq!(finished_state.1, through_id);
    assert_eq!(finished_state.2, Some(through_id));

    let ai_link = link(&pipelines[0], ai.id).await?.expect("AI link after alias change");
    assert_eq!(ai_link.join.decision.as_deref(), Some("excluded"));
    let dormant_link = link(&pipelines[1], dormant.id)
        .await?
        .expect("retained dormant decision");
    assert!(!dormant_link.join.matched);
    assert_eq!(dormant_link.join.decision.as_deref(), Some("excluded"));
    let title_extraction = extraction_for(pipelines[2].id).await?.expect("title extraction");
    assert_eq!(title_extraction.title.as_deref(), Some("Title Term Engineer"));
    assert_eq!(title_extraction.title_key.as_deref(), Some("title term engineer"));
    let title_link = link(&pipelines[2], title_subject.id).await?.expect("title link");
    assert_eq!(title_link.join.decision, None);
    let archived_link = link(&pipelines[3], archived.id).await?.expect("archived link carried");
    assert_eq!(archived_link.join.decision.as_deref(), Some("excluded"));
    assert_eq!(pipeline_link_count(archived_second_id).await?, 0);

    let empty_observations = extraction_for(pipelines[5].id)
        .await?
        .expect("empty observation extraction");
    assert_eq!(empty_observations.observations, Some(json!([])));
    assert!(empty_observations.complete);
    assert!(
        KnowledgeTopic::first_where(KnowledgeTopic::name.eq("Terraform"))
            .await?
            .is_none()
    );
    let local_hint_pipeline = Pipeline::find_or_fail(pipelines[6].id).await?;
    let open_tofu = KnowledgeTopic::first_where(KnowledgeTopic::name.eq("OpenTofu"))
        .await?
        .expect("OpenTofu suggestion from local hints");
    let open_link = link(&local_hint_pipeline, open_tofu.id)
        .await?
        .expect("OpenTofu link from local hints");
    assert_eq!(open_link.join.intent, "preferred");
    assert!(
        link(&pipelines[7], data_tools.id)
            .await?
            .expect("new alias link")
            .join
            .decision
            .is_none()
    );
    for id in ineligible_ids {
        assert!(extraction_for(id).await?.is_none());
        assert_eq!(pipeline_link_count(id).await?, 0);
    }
    assert!(extraction_for(missing_scan.id).await?.is_none());
    assert_eq!(pipeline_link_count(missing_scan.id).await?, 0);
    assert!(extraction_for(above_pipeline.id).await?.is_none());
    assert_eq!(pipeline_link_count(above_pipeline.id).await?, 0);

    let scores_after = scan_scores().await?;
    assert_eq!(scores_after, scores_before);
    http.assert_sent_count(0);

    // A dormant decision becomes live again when the alias returns.
    save_vault_subject(&app, &admin, &dormant, &["Dormant Term"], true).await?;
    let revision = archive_catalog_revision().await?;
    knowledge_actions::start_reindex(revision).await?;
    let (restored_run, _, _, _, _) = reindex_state().await?;
    assert!(restored_run > run_id);
    let _ = finish_reindex_run(restored_run).await?;
    let restored_dormant = link(&pipelines[1], dormant.id).await?.expect("restored dormant link");
    assert!(restored_dormant.join.matched);
    assert_eq!(restored_dormant.join.decision.as_deref(), Some("excluded"));
    assert!(extraction_for(above_pipeline.id).await?.is_some());

    let first_run_links = logical_links().await?;
    let revision = archive_catalog_revision().await?;
    knowledge_actions::start_reindex(revision).await?;
    let (second_run, _, _, _, _) = reindex_state().await?;
    let _ = finish_reindex_run(second_run).await?;
    let second_run_links = logical_links().await?;
    assert_eq!(second_run_links, first_run_links);
    let scores_after = scan_scores().await?;
    assert_eq!(scores_after, scores_before);

    // Gaps from deletion and newly ineligible pipelines still finish the bounded range.
    knowledge_actions::start_reindex(revision).await?;
    let (gap_run, _, gap_through, _, _) = reindex_state().await?;
    let gap_through = gap_through.expect("captured upper ID");
    assert_eq!(knowledge_actions::reindex_batch(gap_run, 0).await?, 100);
    let (_, gap_cursor, _, _, _) = reindex_state().await?;
    let mut last_original = Pipeline::find_or_fail(pipelines[100].id).await?;
    update!(last_original {
        status: PipelineStatus::Failed
    })
    .await?;
    Pipeline::find_or_fail(above_pipeline.id).await?.delete().await?;
    assert_eq!(knowledge_actions::reindex_batch(gap_run, gap_cursor).await?, 0);
    let gap_state = reindex_state().await?;
    assert_eq!(gap_state.1, gap_through);
    assert_eq!(gap_state.2, Some(gap_through));
    http.assert_sent_count(0);
    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_management_reindex_races(app: Application) -> laravel::Result<()> {
    let http = client::fake();
    let admin = User::factory().admin().create().await?;
    let subject = create_vault_subject(&app, &admin, "Race Subject", &["Race Term"], true).await?;
    let mut pipelines = Vec::new();
    for index in 0..155 {
        let job = if index == 151 {
            knowledge_job(Some("Platform Engineer"), Some("OpenTofu is a plus."))
        } else {
            knowledge_job(Some("Platform Engineer"), Some("Race Term required."))
        };
        let url = format!("https://example.org/jobs/reindex-race-{index}");
        let (pipeline, _) = evaluated_job(&job, &url).await?;
        pipelines.push(pipeline);
    }
    let mut indexed = 0;
    loop {
        let count = knowledge_actions::index_batch().await?;
        if count == 0 {
            break;
        }
        indexed += count;
    }
    assert_eq!(indexed, 155);

    let malformed = &pipelines[49];
    let last_committed_id = pipelines[48].id;
    let malformed_payload =
        serde_json::to_value(knowledge_job(Some("Platform Engineer"), Some("Race Term required.")))?;
    let malformed_links_before = pipeline_link_count(malformed.id).await?;
    let malformed_extraction_before = extraction_for(malformed.id).await?.expect("malformed extraction").id;
    let corrupt = r#"{"title":"SECRET_REINDEX_TEXT""#;
    let malformed_id = malformed.id;
    db::query!("UPDATE pipelines SET payload = {corrupt} WHERE id = {malformed_id}")
        .update()
        .await?;

    let revision = archive_catalog_revision().await?;
    app.post("/admin/knowledge-vault/reindexes")
        .acting_as(&admin)
        .json(json!({"revision": revision}))
        .await
        .assert_redirect();
    let (run_id, started_after, through_id, _, _) = reindex_state().await?;
    assert_eq!(started_after, 0);
    assert_eq!(through_id, Some(pipelines[154].id));

    let error = knowledge_actions::reindex_batch(run_id, 0).await.unwrap_err();
    let message = error.to_string();
    assert!(message.to_lowercase().contains("retry"), "message: {message}");
    assert!(!message.contains("SECRET_REINDEX_TEXT"));
    let (_, cursor_after_error, _, _, _) = reindex_state().await?;
    assert_eq!(cursor_after_error, last_committed_id);
    assert_eq!(
        extraction_for(malformed_id).await?.expect("old extraction kept").id,
        malformed_extraction_before
    );
    assert_eq!(pipeline_link_count(malformed_id).await?, malformed_links_before);

    db::table("pipelines")
        .filter(db::col("id").eq(malformed_id))
        .update(laravel::db::values! { payload: Some(malformed_payload) })
        .await?;
    app.patch(format!("/admin/knowledge-vault/reindexes/{run_id}"))
        .acting_as(&admin)
        .json(json!({"after_id": cursor_after_error}))
        .await
        .assert_redirect();
    let (_, current_cursor, _, _, _) = reindex_state().await?;
    assert_eq!(current_cursor, pipelines[148].id);

    // Replaying an older cursor cannot advance or overwrite newer progress.
    app.patch(format!("/admin/knowledge-vault/reindexes/{run_id}"))
        .acting_as(&admin)
        .json(json!({"after_id": cursor_after_error}))
        .await
        .assert_status(422)
        .assert_invalid(&["after_id"]);
    assert_eq!(reindex_state().await?.1, current_cursor);

    // A review submitted between requests follows the subject through later replacement.
    resolve_vault_decision(&app, &admin, subject.id, pipelines[150].id, "excluded").await?;
    let reviewed_decision = link(&pipelines[150], subject.id)
        .await?
        .expect("reviewed link")
        .join
        .decision
        .clone();
    assert_eq!(reviewed_decision.as_deref(), Some("excluded"));

    // Replacing the scan drops the old extraction; reindex reads the current scan.
    let replaced = &pipelines[151];
    let replaced_id = replaced.id;
    let old_scan = Scan::first_where(Scan::pipeline_id.eq(replaced_id))
        .await?
        .expect("old scan");
    old_scan.delete().await?;
    assert!(extraction_for(replaced_id).await?.is_none());
    let new_scan = new_test_scan(
        replaced,
        vec![RequirementMatch {
            requirement: "OpenTofu".into(),
            importance: Importance::Critical,
            matched: Match::Strong,
            evidence: "OpenTofu is a plus.".into(),
        }],
        4.5,
        Decision::Apply,
    )
    .await?;
    let new_scan_id = new_scan.id;

    // Editing matching rules invalidates the active run and offers a restart.
    save_vault_subject(&app, &admin, &subject, &["Race Term"], false).await?;
    let current_revision = archive_catalog_revision().await?;
    let stale_error = knowledge_actions::reindex_batch(run_id, current_cursor)
        .await
        .unwrap_err();
    assert_eq!(stale_error.status().as_u16(), 422);
    assert_eq!(reindex_state().await?.1, current_cursor);
    app.patch(format!("/admin/knowledge-vault/reindexes/{run_id}"))
        .acting_as(&admin)
        .json(json!({"after_id": current_cursor}))
        .await
        .assert_status(422)
        .assert_invalid(&["revision"]);
    assert_eq!(reindex_state().await?.1, current_cursor);
    let settings = app
        .get("/admin/knowledge-vault/settings?section=categories")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let stale = settings.page().props["reindex"]["stale"].as_bool().unwrap_or(false);
    assert!(stale);

    knowledge_actions::start_reindex(current_revision).await?;
    let (restarted_run, restarted_after, restarted_through, restarted_revision, _) = reindex_state().await?;
    assert!(restarted_run > run_id);
    assert_eq!(restarted_after, 0);
    assert_eq!(restarted_through, Some(pipelines[154].id));
    assert_eq!(restarted_revision, Some(current_revision));
    assert_eq!(finish_reindex_run(restarted_run).await?, 155);

    let later_link = link(&pipelines[150], subject.id).await?.expect("later link");
    let decision = later_link.join.decision.as_deref();
    assert_eq!(decision, Some("excluded"));
    let replaced_extraction = extraction_for(replaced_id).await?.expect("replaced scan extraction");
    assert_eq!(replaced_extraction.scan_id, new_scan_id);
    let open_tofu = KnowledgeTopic::first_where(KnowledgeTopic::name.eq("OpenTofu"))
        .await?
        .expect("OpenTofu suggestion");
    let replaced_pipeline = Pipeline::find_or_fail(replaced_id).await?;
    let scan_link = link(&replaced_pipeline, open_tofu.id)
        .await?
        .expect("link from replaced scan hints");
    assert_eq!(scan_link.join.intent, "preferred");
    let updated_rule = link(&pipelines[0], subject.id).await?.expect("rule link");
    assert_eq!(updated_rule.join.intent, "required");
    http.assert_sent_count(0);
    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_management_title_only(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let subject = create_vault_subject(&app, &admin, "Title Tech", &["Title Term"], false).await?;
    let quiet = create_vault_subject(&app, &admin, "Quiet Tech", &["Quiet Term"], false).await?;
    let catalog = Catalog::load().await?;
    let base = 1_700_000_000_i64;

    let mut title_pipelines = Vec::new();
    for index in 0..26 {
        let (company, title) = match index {
            0 => (Some("Acme"), "Title Term Backend Role".to_string()),
            1 => (Some("Cedar"), "Title Term Frontend Role".to_string()),
            _ => (Some("Globex"), format!("Title Term Engineer {index:02}")),
        };
        let job = job_with_company(company, Some(&title), Some("Build internal tools."));
        let (pipeline, scan) =
            indexed_job(&catalog, &job, &format!("https://example.org/jobs/title-only-{index}")).await?;
        // Pipelines 24 and 25 share the newest evaluation time so the pipeline ID tie-breaker applies.
        let second = if index == 24 { base + 25 } else { base + index as i64 };
        let evaluated_at = laravel::time::Timestamp::from_second(second).expect("valid timestamp");
        let mut row = Scan::find_or_fail(scan.id).await?;
        update!(row { evaluated_at }).await?;
        title_pipelines.push((pipeline, title));
    }

    let demand_job = job_with_company(
        Some("Demand Co"),
        Some("Title Term Demand Engineer"),
        Some("Title Term required."),
    );
    let (demand_pipeline, _) = indexed_job(&catalog, &demand_job, "https://example.org/jobs/title-demand").await?;
    assert_eq!(
        link(&demand_pipeline, subject.id)
            .await?
            .expect("demand link")
            .join
            .intent,
        "required"
    );

    let neutral_job = job_with_company(
        Some("Neutral Co"),
        Some("Title Term Neutral Engineer"),
        Some("Benefits: Title Term training budget"),
    );
    let (neutral_pipeline, _) = indexed_job(&catalog, &neutral_job, "https://example.org/jobs/title-neutral").await?;
    let neutral_link = link(&neutral_pipeline, subject.id).await?.expect("neutral link");
    assert_eq!(neutral_link.join.intent, "mention");
    assert_eq!(neutral_link.join.passages.0.len(), 2);

    let negated_job = job_with_company(
        Some("Negated Co"),
        Some("Title Term Negated Engineer"),
        Some("No Title Term experience required."),
    );
    let (negated_pipeline, _) = indexed_job(&catalog, &negated_job, "https://example.org/jobs/title-negated").await?;
    assert!(link(&negated_pipeline, subject.id).await?.is_none());

    let disputed_job = job_with_company(
        Some("Disputed Co"),
        Some("Title Term Disputed Engineer"),
        Some("Title Term required. Title Term is not required."),
    );
    let (disputed_pipeline, _) =
        indexed_job(&catalog, &disputed_job, "https://example.org/jobs/title-disputed").await?;
    assert_eq!(
        link(&disputed_pipeline, subject.id)
            .await?
            .expect("disputed link")
            .join
            .intent,
        "review"
    );

    let page = app
        .get(format!("/admin/knowledge-vault/topics/{}", subject.id))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    page.has_count("title_matches.rows", 25)
        .equals("title_matches.pagination.total", 26)
        .equals("topic.counts.postings", 1)
        .equals("pagination.total", 1);
    page.equals("title_matches.pagination.page", 1)
        .equals("title_matches.pagination.per_page", 25)
        .equals("title_matches.pagination.last_page", 2)
        .equals("title_matches.rows.0.pipeline_id", title_pipelines[24].0.id)
        .equals("title_matches.rows.0.title", "Title Term Engineer 24")
        .equals("title_matches.rows.0.company", "Globex")
        .equals("title_matches.rows.1.pipeline_id", title_pipelines[25].0.id)
        .equals("title_matches.rows.2.pipeline_id", title_pipelines[23].0.id)
        .equals("title_matches.rows.24.pipeline_id", title_pipelines[1].0.id)
        .has_count("evidence.data", 1)
        .equals("evidence.data.0.pipeline_id", demand_pipeline.id);
    let row_keys: HashSet<&str> = page.page().props["title_matches"]["rows"][0]
        .as_object()
        .expect("title row object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        row_keys,
        HashSet::from(["pipeline_id", "company", "title", "evaluated_at"])
    );

    let page_two = app
        .get(format!("/admin/knowledge-vault/topics/{}?title_page=2", subject.id))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    page_two
        .has_count("title_matches.rows", 1)
        .equals("title_matches.pagination.page", 2)
        .equals("title_matches.pagination.total", 26)
        .equals("title_matches.rows.0.pipeline_id", title_pipelines[0].0.id)
        .equals("title_matches.rows.0.title", "Title Term Backend Role")
        .equals("title_matches.rows.0.company", "Acme")
        .equals("topic.counts.postings", 1)
        .equals("pagination.total", 1);

    let company_filtered = app
        .get(format!("/admin/knowledge-vault/topics/{}?company=Cedar", subject.id))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    company_filtered
        .equals("title_matches.pagination.total", 1)
        .has_count("title_matches.rows", 1)
        .equals("title_matches.rows.0.pipeline_id", title_pipelines[1].0.id)
        .equals("title_matches.rows.0.title", "Title Term Frontend Role")
        .equals("title_matches.rows.0.company", "Cedar")
        .equals("topic.counts.postings", 0)
        .equals("pagination.total", 0);
    let role_filtered = app
        .get(format!("/admin/knowledge-vault/topics/{}?role=engineer", subject.id))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    role_filtered
        .equals("title_matches.pagination.total", 24)
        .equals("title_matches.pagination.last_page", 1)
        .equals("title_matches.rows.0.pipeline_id", title_pipelines[24].0.id)
        .equals("topic.counts.postings", 1);
    let combined_filtered = app
        .get(format!(
            "/admin/knowledge-vault/topics/{}?company=Cedar&role=frontend",
            subject.id
        ))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    combined_filtered
        .equals("title_matches.pagination.total", 1)
        .equals("title_matches.rows.0.pipeline_id", title_pipelines[1].0.id)
        .equals("topic.counts.postings", 0);

    let quiet_job = job_with_company(
        Some("Quiet Co"),
        Some("Quiet Term Engineer"),
        Some("Build internal tools."),
    );
    let (quiet_pipeline, _) = indexed_job(&catalog, &quiet_job, "https://example.org/jobs/quiet-title").await?;
    app.get("/admin/knowledge-vault?q=quiet")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .has_count("topics", 0);
    let quiet_all = app
        .get("/admin/knowledge-vault?scope=all&q=quiet")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    quiet_all
        .has_count("topics", 1)
        .equals("topics.0.name", "Quiet Tech")
        .equals("topics.0.counts.postings", 0);
    let quiet_show = app
        .get(format!("/admin/knowledge-vault/topics/{}", quiet.id))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    quiet_show
        .equals("topic.counts.postings", 0)
        .equals("pagination.total", 0)
        .equals("title_matches.pagination.total", 1)
        .has_count("title_matches.rows", 1)
        .equals("title_matches.rows.0.pipeline_id", quiet_pipeline.id)
        .equals("title_matches.rows.0.title", "Quiet Term Engineer");

    let retained_pipeline = title_pipelines[2].0.id;
    let topic_id = subject.id;
    let decision = "required";
    db::query!("UPDATE knowledge_topic_pipeline SET decision = {decision} WHERE topic_id = {topic_id} AND pipeline_id = {retained_pipeline}")
        .update()
        .await?;
    let retained = app
        .get(format!("/admin/knowledge-vault/topics/{}", subject.id))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    retained
        .equals("title_matches.pagination.total", 26)
        .equals("topic.counts.postings", 1)
        .equals("pagination.total", 1)
        .has_count("evidence.data", 1)
        .equals("evidence.data.0.pipeline_id", demand_pipeline.id);

    let decision = "excluded";
    db::query!("UPDATE knowledge_topic_pipeline SET decision = {decision} WHERE topic_id = {topic_id} AND pipeline_id = {retained_pipeline}")
        .update()
        .await?;
    let excluded = app
        .get(format!("/admin/knowledge-vault/topics/{}", subject.id))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    excluded
        .equals("title_matches.pagination.total", 25)
        .equals("topic.counts.postings", 1)
        .equals("pagination.total", 1);

    db::query!("UPDATE knowledge_topic_pipeline SET decision = NULL WHERE topic_id = {topic_id} AND pipeline_id = {retained_pipeline}")
        .update()
        .await?;
    let dormant_pipeline = title_pipelines[3].0.id;
    db::query!("UPDATE knowledge_topic_pipeline SET matched = 0 WHERE topic_id = {topic_id} AND pipeline_id = {dormant_pipeline}")
        .update()
        .await?;
    let dormant = app
        .get(format!("/admin/knowledge-vault/topics/{}", subject.id))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    dormant
        .equals("title_matches.pagination.total", 25)
        .equals("topic.counts.postings", 1)
        .equals("pagination.total", 1);

    let version = page.page().version.clone();
    let partial = app
        .get(format!("/admin/knowledge-vault/topics/{}", subject.id))
        .header("x-inertia", "true")
        .header("x-inertia-version", version)
        .header("x-inertia-partial-component", "admin/Knowledge/Show")
        .header("x-inertia-partial-data", "evidence")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    partial.missing("title_matches").has_count("evidence.data", 1);
    Ok(())
}

#[cfg(not(feature = "standalone"))]
async fn pending_topic_count() -> laravel::Result<usize> {
    Ok(KnowledgeTopic::query()
        .filter(KnowledgeTopic::status.eq(TopicStatus::Pending))
        .count()
        .await? as usize)
}

#[cfg(not(feature = "standalone"))]
async fn positive_votes(topic_id: i64) -> laravel::Result<usize> {
    let rows: Vec<(Option<String>, String)> = db::table("knowledge_topic_pipeline")
        .select(["decision", "intent"])
        .filter(db::col("topic_id").eq(topic_id))
        .get()
        .await?;
    Ok(rows
        .into_iter()
        .filter(|(decision, intent)| {
            let effective = decision.as_deref().unwrap_or(intent.as_str());
            matches!(effective, "required" | "alternative" | "preferred" | "responsibility")
        })
        .count())
}

#[cfg(not(feature = "standalone"))]
struct FileDatabase {
    dir: tempfile::TempDir,
    url: String,
}

#[cfg(not(feature = "standalone"))]
impl FileDatabase {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("knowledge-review.sqlite");
        let url = format!(
            "sqlite://{}?mode=rwc&journal_mode=wal&busy_timeout=5000&foreign_keys=on",
            path.display()
        );
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_cv-rust"))
            .args(["migrate", "--force"])
            .current_dir(dir.path())
            .env_clear()
            .env("APP_ENV", "testing")
            .env("APP_KEY", "01234567890123456789012345678901")
            .env("CV_TYPE", "full_stack_developer")
            .env("CV_SEED_DIR", "")
            .env("DATABASE_URL", &url)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "migrate failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Self { dir, url }
    }

    fn app(&self) -> Application {
        app::configure()
            .for_testing(self.dir.path())
            .with_envs([
                ("DATABASE_URL", self.url.as_str()),
                ("CV_SEED_DIR", ""),
                ("CV_TYPE", "full_stack_developer"),
                ("QUEUE_CONNECTION", "sync"),
                ("SESSION_DRIVER", "memory"),
                ("CACHE_STORE", "memory"),
            ])
            .create()
    }
}

#[cfg(not(feature = "standalone"))]
async fn review_concurrent_accept_merge() -> laravel::Result<()> {
    let database = FileDatabase::new();
    let first_app = database.app();
    let second_app = database.app();

    let (admin, kube_id, kubernetes_id) = first_app
        .scope(async || {
            let admin = User::factory().admin().create().await?;
            let catalog = Catalog::load().await?;
            let kubernetes_id = catalog.lookup("Kubernetes").unwrap().id;
            let kube = create!(KnowledgeTopic {
                name: "Kube",
                category_id: category_id("Infrastructure").await,
                status: TopicStatus::Pending,
            })
            .await?;
            create!(KnowledgeTopicAlias {
                key: "kube",
                topic_id: kube.id,
                spelling: "Kube",
            })
            .await?;
            Ok::<_, laravel::Error>((admin, kube.id, kubernetes_id))
        })
        .await?;

    let url = format!("/admin/knowledge-vault/suggestions/{kube_id}");
    let accept = first_app
        .patch(&url)
        .acting_as(&admin)
        .json(json!({ "action": "accept" }));
    let merge = second_app.patch(&url).acting_as(&admin).json(json!({
        "action": "merge",
        "target_id": kubernetes_id,
    }));
    let (accept_response, merge_response) = tokio::join!(accept, merge);
    for response in [&accept_response, &merge_response] {
        let status = response.status().as_u16();
        assert!(status == 422 || response.status().is_redirection(), "status: {status}");
    }

    first_app
        .scope(async || {
            let aliases = KnowledgeTopicAlias::query()
                .filter(KnowledgeTopicAlias::key.eq("kube"))
                .get()
                .await?;
            assert_eq!(aliases.len(), 1);
            let alias = &aliases[0];
            match KnowledgeTopic::find(kube_id).await? {
                Some(source) => {
                    assert_eq!(source.status, TopicStatus::Accepted);
                    assert_eq!(alias.topic_id, source.id);
                }
                None => {
                    assert_eq!(alias.topic_id, kubernetes_id);
                }
            }
            let pending = KnowledgeTopic::query()
                .filter(KnowledgeTopic::status.eq(TopicStatus::Pending))
                .count()
                .await?;
            assert_eq!(pending, 0);
            assert_eq!(
                KnowledgeTopic::find_or_fail(kubernetes_id).await?.status,
                TopicStatus::Accepted
            );
            Ok::<(), laravel::Error>(())
        })
        .await?;

    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_review_merges_once(app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let kubernetes_id = catalog.lookup("Kubernetes").unwrap().id;
    let job_one = knowledge_job(Some("Platform Engineer"), Some("Kube required."));
    let observation_one = [Observation {
        term: "Kube".into(),
        category: "Infrastructure".into(),
        intent: Intent::Required,
        evidence: "Kube required.".into(),
    }];
    let (first, first_scan) = evaluated_job(&job_one, "https://example.org/jobs/merge-1").await?;
    knowledge_actions::replace(&catalog, &first, &first_scan, &job_one, Some(&observation_one), true).await?;

    let job_two = knowledge_job(Some("Backend Engineer"), Some("Kube required. Kubernetes preferred."));
    let observation_two = [Observation {
        term: "Kube".into(),
        category: "Infrastructure".into(),
        intent: Intent::Required,
        evidence: "Kube required.".into(),
    }];
    let (second, second_scan) = evaluated_job(&job_two, "https://example.org/jobs/merge-2").await?;
    knowledge_actions::replace(&catalog, &second, &second_scan, &job_two, Some(&observation_two), true).await?;

    let kube = KnowledgeTopic::first_where(KnowledgeTopic::name.eq("Kube"))
        .await?
        .expect("pending Kube suggestion");
    assert_eq!(kube.status, TopicStatus::Pending);
    assert_ne!(kube.id, kubernetes_id);
    assert_eq!(topic_link_count(kube.id).await?, 2);

    knowledge_actions::review(kube.id, knowledge_actions::Review::Merge(kubernetes_id)).await?;
    let repeated = knowledge_actions::review(kube.id, knowledge_actions::Review::Merge(kubernetes_id)).await;
    assert!(repeated.is_err());

    let admin = User::factory().admin().create().await?;
    let target = kubernetes_id.to_string();
    app.patch(format!("/admin/knowledge-vault/suggestions/{}", kube.id))
        .acting_as(&admin)
        .from("/admin/knowledge-vault/suggestions")
        .form([("action", "merge"), ("target_id", target.as_str())])
        .await
        .assert_redirect_back_with_errors(&["action"]);

    let job_count = db::table("knowledge_topic_pipeline")
        .filter(db::col("topic_id").eq(kubernetes_id))
        .count()
        .await?;
    assert_eq!(job_count, 2);
    let overlap = link(&second, kubernetes_id)
        .await?
        .expect("overlapping Kubernetes link");
    let overlap_passages: Vec<Passage> = overlap
        .join
        .passages
        .iter()
        .cloned()
        .map(serde_json::from_value)
        .collect::<Result<_, _>>()?;
    assert_eq!(overlap_passages.len(), 2);
    assert!(KnowledgeTopic::find(kube.id).await?.is_none());
    let alias = KnowledgeTopicAlias::first_where(KnowledgeTopicAlias::key.eq("kube"))
        .await?
        .expect("moved Kube alias");
    assert_eq!(alias.topic_id, kubernetes_id);
    let catalog = Catalog::load().await?;
    assert_eq!(catalog.lookup("Kube").unwrap().id, kubernetes_id);

    review_concurrent_accept_merge().await?;
    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_review_decisions_persist(app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let go_id = catalog.lookup("Go").unwrap().id;
    let rust_id = catalog.lookup("Rust").unwrap().id;

    let job_a = knowledge_job(
        Some("Platform Engineer"),
        Some("Experience with OpenTofu is a plus. Go"),
    );
    let observation_a = [Observation {
        term: "OpenTofu".into(),
        category: "Infrastructure".into(),
        intent: Intent::Preferred,
        evidence: "Experience with OpenTofu is a plus.".into(),
    }];
    let (pipeline_a, scan_a) = evaluated_job(&job_a, "https://example.org/jobs/review-a").await?;
    knowledge_actions::replace(&catalog, &pipeline_a, &scan_a, &job_a, Some(&observation_a), true).await?;

    let job_b = knowledge_job(Some("Operations Engineer"), Some("Ansible is a plus."));
    let observation_b = [Observation {
        term: "Ansible".into(),
        category: "Infrastructure".into(),
        intent: Intent::Preferred,
        evidence: "Ansible is a plus.".into(),
    }];
    let (pipeline_b, scan_b) = evaluated_job(&job_b, "https://example.org/jobs/review-b").await?;
    knowledge_actions::replace(&catalog, &pipeline_b, &scan_b, &job_b, Some(&observation_b), true).await?;

    let job_c = knowledge_job(Some("Backend Engineer"), Some("Go"));
    let (pipeline_c, scan_c) = evaluated_job(&job_c, "https://example.org/jobs/review-c").await?;
    knowledge_actions::replace(&catalog, &pipeline_c, &scan_c, &job_c, Some(&[]), true).await?;

    let open_tofu = KnowledgeTopic::first_where(KnowledgeTopic::name.eq("OpenTofu"))
        .await?
        .expect("OpenTofu suggestion");
    let ansible = KnowledgeTopic::first_where(KnowledgeTopic::name.eq("Ansible"))
        .await?
        .expect("Ansible suggestion");
    assert_eq!(open_tofu.status, TopicStatus::Pending);
    assert_eq!(ansible.status, TopicStatus::Pending);
    assert_eq!(pending_topic_count().await?, 2);

    assert!(
        knowledge_actions::review(open_tofu.id, knowledge_actions::Review::Merge(open_tofu.id))
            .await
            .is_err()
    );
    assert_eq!(
        KnowledgeTopic::find_or_fail(open_tofu.id).await?.status,
        TopicStatus::Pending
    );
    assert!(
        knowledge_actions::review(open_tofu.id, knowledge_actions::Review::Merge(ansible.id))
            .await
            .is_err()
    );
    assert_eq!(
        KnowledgeTopic::find_or_fail(open_tofu.id).await?.status,
        TopicStatus::Pending
    );

    let open_extraction = extraction_for(pipeline_a.id).await?.expect("pipeline A extraction");
    knowledge_actions::review(open_tofu.id, knowledge_actions::Review::Accept(None)).await?;
    let accepted = KnowledgeTopic::find_or_fail(open_tofu.id).await?;
    assert_eq!(accepted.status, TopicStatus::Accepted);
    let open_link = link(&pipeline_a, open_tofu.id).await?.expect("accepted OpenTofu link");
    assert_eq!(open_link.join.extraction_id, open_extraction.id);
    assert!(
        KnowledgeTopicAlias::first_where(KnowledgeTopicAlias::key.eq("opentofu"))
            .await?
            .is_some()
    );
    assert!(
        knowledge_actions::review(open_tofu.id, knowledge_actions::Review::Dismiss)
            .await
            .is_err()
    );

    knowledge_actions::review(ansible.id, knowledge_actions::Review::Dismiss).await?;
    let dismissed = KnowledgeTopic::find_or_fail(ansible.id).await?;
    assert_eq!(dismissed.status, TopicStatus::Dismissed);
    assert_eq!(dismissed.name, "Ansible");
    assert!(
        KnowledgeTopicAlias::first_where(KnowledgeTopicAlias::key.eq("ansible"))
            .await?
            .is_some()
    );
    assert_eq!(topic_link_count(ansible.id).await?, 0);
    assert!(
        knowledge_actions::review(ansible.id, knowledge_actions::Review::Accept(None))
            .await
            .is_err()
    );

    let extraction_a = extraction_for(pipeline_a.id).await?.expect("pipeline A extraction");
    let extraction_b = extraction_for(pipeline_b.id).await?.expect("pipeline B extraction");
    let extraction_c_old = extraction_for(pipeline_c.id).await?.expect("pipeline C extraction").id;
    assert_eq!(link(&pipeline_a, go_id).await?.unwrap().join.intent, "review");
    let go_link_before = link(&pipeline_a, go_id).await?.unwrap();
    assert_eq!(go_link_before.join.decision, None);

    knowledge_actions::resolve(
        go_id,
        pipeline_a.id,
        extraction_a.id,
        knowledge_actions::Decision::Excluded,
    )
    .await?;
    let go_link = link(&pipeline_a, go_id).await?.unwrap();
    assert_eq!(go_link.join.decision.as_deref(), Some("excluded"));
    assert_eq!(go_link.join.intent, "review");
    assert_eq!(link(&pipeline_a, open_tofu.id).await?.unwrap().join.decision, None);
    assert_eq!(link(&pipeline_c, go_id).await?.unwrap().join.decision, None);

    assert!(
        knowledge_actions::resolve(
            open_tofu.id,
            pipeline_a.id,
            extraction_a.id,
            knowledge_actions::Decision::Required
        )
        .await
        .is_err()
    );
    assert!(
        knowledge_actions::resolve(
            rust_id,
            pipeline_a.id,
            extraction_a.id,
            knowledge_actions::Decision::Required
        )
        .await
        .is_err()
    );
    assert!(
        knowledge_actions::resolve(
            go_id,
            pipeline_b.id,
            extraction_b.id,
            knowledge_actions::Decision::Required
        )
        .await
        .is_err()
    );
    assert_eq!(
        link(&pipeline_a, go_id).await?.unwrap().join.decision.as_deref(),
        Some("excluded")
    );
    assert_eq!(link(&pipeline_a, open_tofu.id).await?.unwrap().join.decision, None);
    assert!(link(&pipeline_b, go_id).await?.is_none());

    let catalog = Catalog::load().await?;
    knowledge_actions::replace(&catalog, &pipeline_a, &scan_a, &job_a, Some(&observation_a), true).await?;
    knowledge_actions::replace(&catalog, &pipeline_b, &scan_b, &job_b, Some(&observation_b), true).await?;
    knowledge_actions::replace(&catalog, &pipeline_c, &scan_c, &job_c, Some(&[]), true).await?;

    let pending_count = pending_topic_count().await?;
    let opentofu_votes = positive_votes(open_tofu.id).await?;
    let go_votes = positive_votes(go_id).await?;
    assert_eq!((pending_count, opentofu_votes, go_votes), (0, 1, 0));
    assert_eq!(
        link(&pipeline_a, go_id).await?.unwrap().join.decision.as_deref(),
        Some("excluded")
    );
    assert_eq!(
        KnowledgeTopic::query()
            .filter(KnowledgeTopic::name.eq("Ansible"))
            .count()
            .await?,
        1
    );

    let extraction_c = extraction_for(pipeline_c.id).await?.unwrap();
    assert_ne!(extraction_c.id, extraction_c_old);
    assert!(
        knowledge_actions::resolve(
            go_id,
            pipeline_c.id,
            extraction_c_old,
            knowledge_actions::Decision::Required
        )
        .await
        .is_err()
    );
    assert_eq!(link(&pipeline_c, go_id).await?.unwrap().join.decision, None);

    let admin = User::factory().admin().create().await?;
    let stale_extraction = extraction_c_old.to_string();
    app.patch(format!(
        "/admin/knowledge-vault/topics/{go_id}/matches/{}",
        pipeline_c.id
    ))
    .acting_as(&admin)
    .from("/admin/knowledge-vault/suggestions")
    .form([("extraction_id", stale_extraction.as_str()), ("decision", "required")])
    .await
    .assert_redirect_back_with_errors(&["extraction_id"]);
    assert_eq!(link(&pipeline_c, go_id).await?.unwrap().join.decision, None);

    let changed_job_a = knowledge_job(Some("Platform Engineer"), Some("Go required."));
    let mut row = Pipeline::find_or_fail(pipeline_a.id).await?;
    let payload = Some(serde_json::to_value(&changed_job_a)?);
    update!(row { payload }).await?;
    knowledge_actions::replace(&catalog, &pipeline_a, &scan_a, &changed_job_a, Some(&[]), true).await?;
    let changed_extraction = extraction_for(pipeline_a.id).await?.unwrap();
    assert_ne!(changed_extraction.id, extraction_a.id);
    let refreshed_go = link(&pipeline_a, go_id).await?.unwrap();
    assert_eq!(refreshed_go.join.intent, "required");
    assert_eq!(refreshed_go.join.decision, None);
    assert!(
        knowledge_actions::resolve(
            go_id,
            pipeline_a.id,
            extraction_a.id,
            knowledge_actions::Decision::Preferred
        )
        .await
        .is_err()
    );
    assert!(
        knowledge_actions::resolve(
            go_id,
            pipeline_a.id,
            extraction_c.id,
            knowledge_actions::Decision::Preferred
        )
        .await
        .is_err()
    );
    assert_eq!(link(&pipeline_a, go_id).await?.unwrap().join.decision, None);
    Ok(())
}

#[cfg(not(feature = "standalone"))]
fn disabled_knowledge_app() -> Application {
    app::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DATABASE_URL", "postgres://postgres@127.0.0.1:1/disabled_test"),
            ("DB_CONNECTION", "postgres"),
            ("CV_TYPE", "full_stack_developer"),
            ("CV_SEED_DIR", ""),
            ("SESSION_DRIVER", "memory"),
            ("CACHE_STORE", "memory"),
            ("QUEUE_CONNECTION", "sync"),
            ("BROADCAST_CONNECTION", "discard"),
            ("MAIL_MAILER", "log"),
        ])
        .create()
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_review_access(app: Application) -> laravel::Result<()> {
    let http = client::fake();
    let admin = User::factory().admin().create().await?;
    let member = User::factory().create().await?;
    let catalog = Catalog::load().await?;
    let go_id = catalog.lookup("Go").unwrap().id;

    let kube = create!(KnowledgeTopic {
        name: "Kube",
        category_id: category_id("Infrastructure").await,
        status: TopicStatus::Pending,
    })
    .await?;
    create!(KnowledgeTopicAlias {
        key: "kube",
        topic_id: kube.id,
        spelling: "Kube",
    })
    .await?;
    let other_id = category_id("Other").await;
    let dismissed = create!(KnowledgeTopic {
        name: "Reclaim Access",
        category_id: other_id,
        status: TopicStatus::Dismissed,
    })
    .await?;
    create!(KnowledgeTopicAlias {
        key: "reclaim access",
        topic_id: dismissed.id,
        spelling: "Reclaim Access",
    })
    .await?;

    let go_job = knowledge_job(Some("Backend Engineer"), Some("Go"));
    let (go_pipeline, go_scan) = evaluated_job(&go_job, "https://example.org/jobs/access-go").await?;
    knowledge_actions::replace(&catalog, &go_pipeline, &go_scan, &go_job, Some(&[]), true).await?;
    let go_extraction = extraction_for(go_pipeline.id).await?.unwrap();

    let suggestion_url = format!("/admin/knowledge-vault/suggestions/{}", kube.id);
    let match_url = format!("/admin/knowledge-vault/topics/{go_id}/matches/{}", go_pipeline.id);
    let extraction_id = go_extraction.id.to_string();
    let settings_url = "/admin/knowledge-vault/settings?section=categories";
    let categories_url = "/admin/knowledge-vault/categories";
    let subjects_url = "/admin/knowledge-vault/subjects";
    let subject_url = format!("/admin/knowledge-vault/subjects/{go_id}");
    let reclaim_url = format!("/admin/knowledge-vault/reclaims/{}", dismissed.id);
    let other_id_value = other_id.to_string();
    let languages_id = category_id("Languages").await;
    let category_url = format!("/admin/knowledge-vault/categories/{languages_id}");

    let topic_url = format!("/admin/knowledge-vault/topics/{go_id}");
    app.patch(&topic_url)
        .form([("category", "Other")])
        .await
        .assert_redirect_to("/admin/login");
    app.patch(&topic_url)
        .acting_as(&member)
        .form([("category", "Other")])
        .await
        .assert_status(404);
    disabled_knowledge_app()
        .patch(&topic_url)
        .acting_as(&admin)
        .form([("category", "Other")])
        .await
        .assert_status(404);

    app.get(settings_url).await.assert_redirect_to("/admin/login");
    app.post(categories_url)
        .form([
            ("name", "Guest Category"),
            ("make_fallback", "false"),
            ("revision", "1"),
        ])
        .await
        .assert_redirect_to("/admin/login");
    app.patch(&category_url)
        .form([("name", "Guest Rename"), ("make_fallback", "false"), ("revision", "1")])
        .await
        .assert_redirect_to("/admin/login");
    app.delete(&category_url)
        .form([("revision", "1"), ("confirmed", "true")])
        .await
        .assert_redirect_to("/admin/login");
    app.post(subjects_url)
        .form([
            ("name", "Guest Subject"),
            ("category_id", other_id_value.as_str()),
            ("revision", "1"),
        ])
        .await
        .assert_redirect_to("/admin/login");
    app.patch(&subject_url)
        .form([
            ("name", "Guest Rename"),
            ("category_id", other_id_value.as_str()),
            ("revision", "1"),
        ])
        .await
        .assert_redirect_to("/admin/login");
    app.post(&reclaim_url)
        .form([("target_id", ""), ("revision", "1")])
        .await
        .assert_redirect_to("/admin/login");

    app.get(settings_url).acting_as(&member).await.assert_status(404);
    app.post(categories_url)
        .acting_as(&member)
        .json(json!({"name": "Member Category", "make_fallback": false, "revision": 1}))
        .await
        .assert_status(404);
    app.patch(&category_url)
        .acting_as(&member)
        .json(json!({"name": "Member Rename", "make_fallback": false, "revision": 1}))
        .await
        .assert_status(404);
    app.delete(&category_url)
        .acting_as(&member)
        .json(json!({"destination_id": null, "revision": 1, "confirmed": true}))
        .await
        .assert_status(404);
    app.post(subjects_url)
        .acting_as(&member)
        .json(json!({
            "name": "Member Subject",
            "category_id": other_id,
            "aliases": [],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": 1,
        }))
        .await
        .assert_status(404);
    app.patch(&subject_url)
        .acting_as(&member)
        .json(json!({
            "name": "Member Rename",
            "category_id": other_id,
            "aliases": [],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": 1,
        }))
        .await
        .assert_status(404);
    app.post(&reclaim_url)
        .acting_as(&member)
        .json(json!({"target_id": null, "revision": 1}))
        .await
        .assert_status(404);

    disabled_knowledge_app()
        .get(settings_url)
        .acting_as(&admin)
        .await
        .assert_status(404);
    disabled_knowledge_app()
        .post(categories_url)
        .acting_as(&admin)
        .json(json!({"name": "Disabled Category", "make_fallback": false, "revision": 1}))
        .await
        .assert_status(404);
    disabled_knowledge_app()
        .patch(&category_url)
        .acting_as(&admin)
        .json(json!({"name": "Disabled Rename", "make_fallback": false, "revision": 1}))
        .await
        .assert_status(404);
    disabled_knowledge_app()
        .delete(&category_url)
        .acting_as(&admin)
        .json(json!({"destination_id": null, "revision": 1, "confirmed": true}))
        .await
        .assert_status(404);
    disabled_knowledge_app()
        .post(subjects_url)
        .acting_as(&admin)
        .json(json!({
            "name": "Disabled Subject",
            "category_id": other_id,
            "aliases": [],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": 1,
        }))
        .await
        .assert_status(404);
    disabled_knowledge_app()
        .patch(&subject_url)
        .acting_as(&admin)
        .json(json!({
            "name": "Disabled Rename",
            "category_id": other_id,
            "aliases": [],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": 1,
        }))
        .await
        .assert_status(404);
    disabled_knowledge_app()
        .post(&reclaim_url)
        .acting_as(&admin)
        .json(json!({"target_id": null, "revision": 1}))
        .await
        .assert_status(404);
    assert_eq!(KnowledgeCategory::find_or_fail(languages_id).await?.name, "Languages");
    assert_eq!(
        KnowledgeTopic::find_or_fail(dismissed.id).await?.status,
        TopicStatus::Dismissed
    );
    assert!(
        KnowledgeTopic::first_where(KnowledgeTopic::name.eq("Member Subject"))
            .await?
            .is_none()
    );
    assert!(
        KnowledgeTopic::first_where(KnowledgeTopic::name.eq("Disabled Subject"))
            .await?
            .is_none()
    );
    assert!(
        KnowledgeCategory::first_where(KnowledgeCategory::name.eq("Member Category"))
            .await?
            .is_none()
    );

    let reindex_state_before_unauthorized = reindex_state().await?;
    app.patch(&suggestion_url)
        .form([("action", "accept")])
        .await
        .assert_redirect_to("/admin/login");
    app.patch(&match_url)
        .form([("extraction_id", extraction_id.as_str()), ("decision", "excluded")])
        .await
        .assert_redirect_to("/admin/login");
    app.post("/admin/knowledge-vault/indexes")
        .form(std::collections::HashMap::<String, String>::new())
        .await
        .assert_redirect_to("/admin/login");
    app.post("/admin/knowledge-vault/reindexes")
        .form([("revision", "1")])
        .await
        .assert_redirect_to("/admin/login");
    app.patch("/admin/knowledge-vault/reindexes/1")
        .form([("after_id", "0")])
        .await
        .assert_redirect_to("/admin/login");

    app.patch(&suggestion_url)
        .acting_as(&member)
        .form([("action", "accept")])
        .await
        .assert_status(404);
    app.patch(&match_url)
        .acting_as(&member)
        .form([("extraction_id", extraction_id.as_str()), ("decision", "excluded")])
        .await
        .assert_status(404);
    app.post("/admin/knowledge-vault/indexes")
        .acting_as(&member)
        .form(std::collections::HashMap::<String, String>::new())
        .await
        .assert_status(404);
    app.post("/admin/knowledge-vault/reindexes")
        .acting_as(&member)
        .json(json!({"revision": 1}))
        .await
        .assert_status(404);
    app.patch("/admin/knowledge-vault/reindexes/1")
        .acting_as(&member)
        .json(json!({"after_id": 0}))
        .await
        .assert_status(404);

    let disabled = disabled_knowledge_app();
    disabled
        .patch(&suggestion_url)
        .acting_as(&admin)
        .form([("action", "accept")])
        .await
        .assert_status(404);
    disabled
        .patch(&match_url)
        .acting_as(&admin)
        .form([("extraction_id", extraction_id.as_str()), ("decision", "excluded")])
        .await
        .assert_status(404);
    disabled
        .post("/admin/knowledge-vault/indexes")
        .acting_as(&admin)
        .form(std::collections::HashMap::<String, String>::new())
        .await
        .assert_status(404);
    disabled
        .post("/admin/knowledge-vault/reindexes")
        .acting_as(&admin)
        .json(json!({"revision": 1}))
        .await
        .assert_status(404);
    disabled
        .patch("/admin/knowledge-vault/reindexes/1")
        .acting_as(&admin)
        .json(json!({"after_id": 0}))
        .await
        .assert_status(404);
    assert_eq!(reindex_state().await?, reindex_state_before_unauthorized);

    app.patch(&suggestion_url)
        .acting_as(&admin)
        .json(json!({ "action": "bogus" }))
        .await
        .assert_status(422)
        .assert_invalid(&["action"]);
    app.patch(&suggestion_url)
        .acting_as(&admin)
        .json(json!({ "action": "merge" }))
        .await
        .assert_status(422)
        .assert_invalid(&["target_id"]);
    app.patch(&match_url)
        .acting_as(&admin)
        .json(json!({ "extraction_id": go_extraction.id, "decision": "bogus" }))
        .await
        .assert_status(422)
        .assert_invalid(&["decision"]);
    app.post("/admin/knowledge-vault/indexes")
        .acting_as(&admin)
        .json(json!({ "unexpected": true }))
        .await
        .assert_status(422)
        .assert_invalid(&["unexpected"]);

    app.patch(&suggestion_url)
        .acting_as(&admin)
        .form([("action", "accept")])
        .await
        .assert_redirect();
    assert_eq!(
        KnowledgeTopic::find_or_fail(kube.id).await?.status,
        TopicStatus::Accepted
    );
    app.patch(&match_url)
        .acting_as(&admin)
        .form([("extraction_id", extraction_id.as_str()), ("decision", "excluded")])
        .await
        .assert_redirect();
    assert_eq!(
        link(&go_pipeline, go_id).await?.unwrap().join.decision.as_deref(),
        Some("excluded")
    );
    app.post("/admin/knowledge-vault/indexes")
        .acting_as(&admin)
        .form(std::collections::HashMap::<String, String>::new())
        .await
        .assert_redirect()
        .assert_session_has("status", "Indexed 0 saved jobs.");

    let reindex_before_admin = reindex_state().await?;
    app.post("/admin/knowledge-vault/reindexes")
        .acting_as(&admin)
        .json(json!({"unexpected": true}))
        .await
        .assert_status(422)
        .assert_invalid(&["unexpected"]);
    app.post("/admin/knowledge-vault/reindexes")
        .acting_as(&admin)
        .json(json!({"revision": reindex_before_admin.4 - 1}))
        .await
        .assert_status(422)
        .assert_invalid(&["revision"]);
    app.patch("/admin/knowledge-vault/reindexes/999")
        .acting_as(&admin)
        .json(json!({"after_id": 0}))
        .await
        .assert_status(422)
        .assert_invalid(&["after_id"]);
    assert_eq!(reindex_state().await?, reindex_before_admin);
    let reindex_revision = reindex_before_admin.4;
    app.post("/admin/knowledge-vault/reindexes")
        .acting_as(&admin)
        .json(json!({"revision": reindex_revision}))
        .await
        .assert_redirect();
    let (reindex_run, reindex_after, reindex_through, reindex_run_revision, reindex_revision_after) =
        reindex_state().await?;
    assert_eq!(reindex_after, 0);
    assert_eq!(reindex_through, Some(go_pipeline.id));
    assert_eq!(reindex_run_revision, Some(reindex_revision));
    assert_eq!(reindex_revision_after, reindex_revision);
    app.patch(format!("/admin/knowledge-vault/reindexes/{reindex_run}"))
        .acting_as(&admin)
        .json(json!({"after_id": 0}))
        .await
        .assert_redirect();
    let reindex_after_admin = reindex_state().await?;
    assert_eq!(reindex_after_admin.1, reindex_through.unwrap());
    assert_eq!(
        link(&go_pipeline, go_id).await?.unwrap().join.decision.as_deref(),
        Some("excluded")
    );
    app.patch(format!("/admin/knowledge-vault/reindexes/{reindex_run}"))
        .acting_as(&admin)
        .json(json!({"after_id": 0}))
        .await
        .assert_status(422)
        .assert_invalid(&["after_id"]);
    assert_eq!(reindex_state().await?, reindex_after_admin);

    let settings = app
        .get(settings_url)
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    assert_eq!(settings.page().component.as_str(), "admin/Knowledge/Settings");
    settings.has("revision").equals("section", "categories");
    app.post(categories_url)
        .acting_as(&admin)
        .json(json!({"name": "", "make_fallback": false, "revision": 1}))
        .await
        .assert_status(422)
        .assert_invalid(&["name"]);
    app.post(categories_url)
        .acting_as(&admin)
        .json(json!({"name": "Stale Access Category", "make_fallback": false, "revision": 1}))
        .await
        .assert_status(422)
        .assert_invalid(&["revision"]);
    let revision: i64 = db::query!("SELECT revision FROM knowledge_catalog_state WHERE id = 1")
        .scalar()
        .await?
        .unwrap_or_default();
    app.post(categories_url)
        .acting_as(&admin)
        .json(json!({"name": "Access Category", "make_fallback": false, "revision": revision}))
        .await
        .assert_redirect();
    let access_category = KnowledgeCategory::first_where(KnowledgeCategory::name.eq("Access Category"))
        .await?
        .expect("admin-created category");
    app.patch(format!("/admin/knowledge-vault/categories/{}", access_category.id))
        .acting_as(&admin)
        .json(json!({"name": "Access Category Renamed", "make_fallback": false, "revision": revision + 1}))
        .await
        .assert_redirect();
    assert_eq!(
        KnowledgeCategory::find_or_fail(access_category.id).await?.name,
        "Access Category Renamed"
    );
    app.delete(format!("/admin/knowledge-vault/categories/{}", access_category.id))
        .acting_as(&admin)
        .json(json!({"destination_id": null, "revision": revision + 2, "confirmed": true}))
        .await
        .assert_redirect();
    assert!(KnowledgeCategory::find(access_category.id).await?.is_none());

    let current_revision: i64 = db::query!("SELECT revision FROM knowledge_catalog_state WHERE id = 1")
        .scalar()
        .await?
        .unwrap_or_default();
    app.post(subjects_url)
        .acting_as(&admin)
        .json(json!({
            "name": "",
            "category_id": other_id,
            "aliases": [],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": current_revision,
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["name"]);
    app.post(subjects_url)
        .acting_as(&admin)
        .json(json!({
            "name": "Stale Access Subject",
            "category_id": other_id,
            "aliases": [],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": current_revision - 1,
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["revision"]);
    app.patch(&subject_url)
        .acting_as(&admin)
        .json(json!({
            "name": "Go",
            "category_id": 999999,
            "aliases": [],
            "keep_old_name": true,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": current_revision,
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["category_id"]);
    app.post(&reclaim_url)
        .acting_as(&admin)
        .json(json!({"target_id": null, "revision": current_revision - 1}))
        .await
        .assert_status(422)
        .assert_invalid(&["revision"]);
    app.post(subjects_url)
        .acting_as(&admin)
        .json(json!({
            "name": "Access Subject",
            "category_id": other_id,
            "aliases": ["Access Alias"],
            "keep_old_name": false,
            "recognize_versions": true,
            "case_sensitive": false,
            "require_review": false,
            "revision": current_revision,
        }))
        .await
        .assert_redirect();
    let access_subject = KnowledgeTopic::first_where(KnowledgeTopic::name.eq("Access Subject"))
        .await?
        .expect("admin-created subject");
    app.patch(format!("/admin/knowledge-vault/subjects/{}", access_subject.id))
        .acting_as(&admin)
        .json(json!({
            "name": "Access Subject Renamed",
            "category_id": other_id,
            "aliases": ["Access Alias"],
            "keep_old_name": true,
            "recognize_versions": true,
            "case_sensitive": true,
            "require_review": true,
            "revision": current_revision + 1,
        }))
        .await
        .assert_redirect();
    app.post(&reclaim_url)
        .acting_as(&admin)
        .json(json!({"target_id": null, "revision": current_revision + 2}))
        .await
        .assert_redirect();
    assert_eq!(
        KnowledgeTopic::find_or_fail(dismissed.id).await?.status,
        TopicStatus::Accepted
    );
    let settings_subjects = app
        .get("/admin/knowledge-vault/settings?section=subjects&topic_id=1")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    settings_subjects.equals("section", "subjects");

    let archive_active = accepted_subject("Access Archive Subject", "Other", &["Access Archive Subject"]).await?;
    let mut archive_archived =
        accepted_subject("Access Archived Subject", "Other", &["Access Archived Subject"]).await?;
    update!(archive_archived {
        archived_at: Some(laravel::now()),
    })
    .await?;
    let archive_archived = KnowledgeTopic::find_or_fail(archive_archived.id).await?;
    let access_lesson = ready_lesson(go_id, "Access lesson objective", "ACCESS_LESSON_BODY").await?;
    let archived_access_lesson = create!(KnowledgeChapter {
        topic_id: go_id,
        kind: ChapterKind::Lesson,
        objective: "Access archived lesson",
        objective_key: key("Access archived lesson"),
        state: ChapterState::Ready,
        attempt: 1,
        started_at: None,
        content: Some(db::Json(archive_lesson_content("ACCESS_ARCHIVED_BODY"))),
        model: Some("test-model".to_string()),
        generated_at: Some(laravel::now()),
        title: Some("Access archived lesson".to_string()),
        edited_at: None,
        archived_at: Some(laravel::now()),
    })
    .await?;
    let access_outline = create!(KnowledgeChapter {
        topic_id: go_id,
        kind: ChapterKind::Outline,
        objective: "",
        objective_key: "",
        state: ChapterState::Ready,
        attempt: 1,
        started_at: None,
        content: Some(db::Json(archive_outline_content(&["Access lesson objective"]))),
        model: Some("test-model".to_string()),
        generated_at: Some(laravel::now()),
        title: None::<String>,
        edited_at: None,
        archived_at: None,
    })
    .await?;
    let active_subject_archive = format!("/admin/knowledge-vault/archives/subject/{}", archive_active.id);
    let archived_subject_archive = format!("/admin/knowledge-vault/archives/subject/{}", archive_archived.id);
    let active_chapter_archive = format!("/admin/knowledge-vault/archives/chapter/{}", access_lesson.id);
    let archived_chapter_archive = format!("/admin/knowledge-vault/archives/chapter/{}", archived_access_lesson.id);
    let outlined_chapter_archive = format!("/admin/knowledge-vault/archives/chapter/{}", access_outline.id);

    app.post(&active_subject_archive)
        .form([("revision", "1")])
        .await
        .assert_redirect_to("/admin/login");
    app.patch(&archived_subject_archive)
        .form([("revision", "1")])
        .await
        .assert_redirect_to("/admin/login");
    app.delete(&archived_subject_archive)
        .form([("revision", "1"), ("confirmed", "true")])
        .await
        .assert_redirect_to("/admin/login");
    app.post(&active_chapter_archive)
        .form([("revision", "1")])
        .await
        .assert_redirect_to("/admin/login");
    app.patch(&archived_chapter_archive)
        .form([("revision", "1")])
        .await
        .assert_redirect_to("/admin/login");
    app.delete(&archived_chapter_archive)
        .form([("revision", "1"), ("confirmed", "true")])
        .await
        .assert_redirect_to("/admin/login");

    for (method, url, body) in [
        ("POST", &active_subject_archive, json!({"revision": 1})),
        ("PATCH", &archived_subject_archive, json!({"revision": 1})),
        (
            "DELETE",
            &archived_subject_archive,
            json!({"revision": 1, "confirmed": true, "impact": {"aliases": 1, "links": 0, "relations": 0, "resources": 0, "outlines": 0, "lessons": 0}}),
        ),
        ("POST", &active_chapter_archive, json!({"revision": 1})),
        ("PATCH", &archived_chapter_archive, json!({"revision": 1})),
        (
            "DELETE",
            &archived_chapter_archive,
            json!({"revision": 1, "confirmed": true, "impact": {"aliases": 0, "links": 0, "relations": 0, "resources": 0, "outlines": 0, "lessons": 1}}),
        ),
    ] {
        let response = match method {
            "POST" => app.post(url),
            "PATCH" => app.patch(url),
            _ => app.delete(url),
        };
        response.acting_as(&member).json(body.clone()).await.assert_status(404);
    }
    let disabled_archive = disabled_knowledge_app();
    for (method, url, body) in [
        ("POST", &active_subject_archive, json!({"revision": 1})),
        ("PATCH", &archived_subject_archive, json!({"revision": 1})),
        (
            "DELETE",
            &archived_subject_archive,
            json!({"revision": 1, "confirmed": true, "impact": {"aliases": 1, "links": 0, "relations": 0, "resources": 0, "outlines": 0, "lessons": 0}}),
        ),
        ("POST", &active_chapter_archive, json!({"revision": 1})),
        ("PATCH", &archived_chapter_archive, json!({"revision": 1})),
        (
            "DELETE",
            &archived_chapter_archive,
            json!({"revision": 1, "confirmed": true, "impact": {"aliases": 0, "links": 0, "relations": 0, "resources": 0, "outlines": 0, "lessons": 1}}),
        ),
    ] {
        let response = match method {
            "POST" => disabled_archive.post(url),
            "PATCH" => disabled_archive.patch(url),
            _ => disabled_archive.delete(url),
        };
        response.acting_as(&admin).json(body.clone()).await.assert_status(404);
    }
    assert!(
        KnowledgeTopic::find_or_fail(archive_active.id)
            .await?
            .archived_at
            .is_none()
    );
    assert!(
        KnowledgeTopic::find_or_fail(archive_archived.id)
            .await?
            .archived_at
            .is_some()
    );
    assert!(
        KnowledgeChapter::find_or_fail(access_lesson.id)
            .await?
            .archived_at
            .is_none()
    );
    assert!(
        KnowledgeChapter::find_or_fail(archived_access_lesson.id)
            .await?
            .archived_at
            .is_some()
    );

    app.get("/admin/knowledge-vault/settings?section=archive")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("section", "archive");
    app.post("/admin/knowledge-vault/archives/bogus/1")
        .acting_as(&admin)
        .json(json!({"revision": 1}))
        .await
        .assert_status(404);
    let access_revision = archive_catalog_revision().await?;
    app.post(&active_subject_archive)
        .acting_as(&admin)
        .json(json!({"revision": access_revision - 1}))
        .await
        .assert_status(422)
        .assert_invalid(&["revision"]);
    app.delete(&archived_subject_archive)
        .acting_as(&admin)
        .json(json!({
            "revision": access_revision,
            "impact": {"aliases": 1, "links": 0, "relations": 0, "resources": 0, "outlines": 0, "lessons": 0},
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["confirmed"]);
    app.delete(&archived_subject_archive)
        .acting_as(&admin)
        .json(json!({
            "revision": access_revision,
            "confirmed": true,
            "impact": {"aliases": 2, "links": 0, "relations": 0, "resources": 0, "outlines": 0, "lessons": 0},
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["impact"]);
    app.post(&outlined_chapter_archive)
        .acting_as(&admin)
        .json(json!({"revision": 1}))
        .await
        .assert_status(422)
        .assert_invalid(&["revision"]);
    assert!(
        KnowledgeChapter::find_or_fail(access_outline.id)
            .await?
            .archived_at
            .is_none()
    );
    assert!(
        KnowledgeTopic::find_or_fail(archive_active.id)
            .await?
            .archived_at
            .is_none()
    );
    assert!(
        KnowledgeTopic::find_or_fail(archive_archived.id)
            .await?
            .archived_at
            .is_some()
    );
    assert!(
        KnowledgeChapter::find_or_fail(access_lesson.id)
            .await?
            .archived_at
            .is_none()
    );
    assert!(KnowledgeChapter::find(archived_access_lesson.id).await?.is_some());

    let mut revision = archive_catalog_revision().await?;
    app.post(&active_subject_archive)
        .acting_as(&admin)
        .json(json!({"revision": revision}))
        .await
        .assert_redirect();
    assert_eq!(archive_catalog_revision().await?, revision + 1);
    assert!(
        KnowledgeTopic::find_or_fail(archive_active.id)
            .await?
            .archived_at
            .is_some()
    );
    revision += 1;
    app.patch(&active_subject_archive)
        .acting_as(&admin)
        .json(json!({"revision": revision}))
        .await
        .assert_redirect();
    assert_eq!(archive_catalog_revision().await?, revision + 1);
    assert!(
        KnowledgeTopic::find_or_fail(archive_active.id)
            .await?
            .archived_at
            .is_none()
    );
    revision += 1;
    app.post(&active_subject_archive)
        .acting_as(&admin)
        .json(json!({"revision": revision}))
        .await
        .assert_redirect();
    revision += 1;
    app.delete(&active_subject_archive)
        .acting_as(&admin)
        .json(json!({
            "revision": revision,
            "confirmed": true,
            "impact": {"aliases": 1, "links": 0, "relations": 0, "resources": 0, "outlines": 0, "lessons": 0},
        }))
        .await
        .assert_redirect();
    assert_eq!(archive_catalog_revision().await?, revision + 1);
    assert!(KnowledgeTopic::find(archive_active.id).await?.is_none());

    app.post(&active_chapter_archive)
        .acting_as(&admin)
        .json(json!({"revision": 1}))
        .await
        .assert_redirect();
    let archived_chapter = KnowledgeChapter::find_or_fail(access_lesson.id).await?;
    assert!(archived_chapter.archived_at.is_some());
    assert_eq!(archived_chapter.revision, 2);
    app.patch(&active_chapter_archive)
        .acting_as(&admin)
        .json(json!({"revision": 2}))
        .await
        .assert_redirect();
    assert_eq!(KnowledgeChapter::find_or_fail(access_lesson.id).await?.revision, 3);
    app.post(&active_chapter_archive)
        .acting_as(&admin)
        .json(json!({"revision": 3}))
        .await
        .assert_redirect();
    assert_eq!(KnowledgeChapter::find_or_fail(access_lesson.id).await?.revision, 4);
    app.delete(&active_chapter_archive)
        .acting_as(&admin)
        .json(json!({
            "revision": 4,
            "confirmed": true,
            "impact": {"aliases": 0, "links": 0, "relations": 0, "resources": 0, "outlines": 0, "lessons": 1},
        }))
        .await
        .assert_redirect();
    assert!(KnowledgeChapter::find(access_lesson.id).await?.is_none());

    let lesson_active = accepted_subject("Lesson Access Subject", "Other", &["Lesson Access Subject"]).await?;
    let lesson_pending = create!(KnowledgeTopic {
        name: "Lesson Pending Subject",
        category_id: other_id,
        status: TopicStatus::Pending,
    })
    .await?;
    let mut lesson_archived_subject =
        accepted_subject("Lesson Archived Subject", "Other", &["Lesson Archived Subject"]).await?;
    update!(lesson_archived_subject {
        archived_at: Some(laravel::now()),
    })
    .await?;
    let lesson_archived_subject = KnowledgeTopic::find_or_fail(lesson_archived_subject.id).await?;
    let lesson_url = "/admin/knowledge-vault/lessons";
    let lesson_source = ready_lesson(lesson_active.id, "Editable access objective", "ACCESS_EDIT_BODY").await?;
    let lesson_source_row = chapter_row(&app, lesson_active.id, &key("Editable access objective")).await?;
    let lesson_outline = create!(KnowledgeChapter {
        topic_id: lesson_active.id,
        kind: ChapterKind::Outline,
        objective: "",
        objective_key: "",
        state: ChapterState::Ready,
        attempt: 1,
        started_at: None,
        content: Some(db::Json(archive_outline_content(&["Editable access objective"]))),
        model: Some("test-model".to_string()),
        generated_at: Some(laravel::now()),
        title: None::<String>,
        edited_at: None,
        archived_at: None,
    })
    .await?;
    let archived_source_lesson = ready_lesson(
        lesson_archived_subject.id,
        "Archived source objective",
        "ARCHIVED_SOURCE_BODY",
    )
    .await?;
    let archived_source_before =
        chapter_row(&app, lesson_archived_subject.id, &key("Archived source objective")).await?;
    let lesson_edit_url = format!("/admin/knowledge-vault/lessons/{}", lesson_source.id);
    let lesson_input =
        |solution: &str| lesson_content_json("Explain.", vec![lesson_example("Example.", None)], "Try.", solution);

    let rows_before_unauthorized = chapter_rows(&app, lesson_active.id).await?;
    app.post(lesson_url)
        .form(lesson_form(
            lesson_active.id,
            "Guest lesson",
            Some("Guest lesson objective"),
            None,
            "GUEST",
        ))
        .await
        .assert_redirect_to("/admin/login");
    app.patch(&lesson_edit_url)
        .form(lesson_form(
            lesson_active.id,
            "Guest edit",
            Some("Editable access objective"),
            Some(lesson_source_row.revision),
            "GUEST_EDIT",
        ))
        .await
        .assert_redirect_to("/admin/login");
    app.post(lesson_url)
        .acting_as(&member)
        .json(lesson_body(
            lesson_active.id,
            "Member lesson",
            Some("Member lesson objective"),
            None,
            lesson_input("MEMBER"),
        ))
        .await
        .assert_status(404);
    app.patch(&lesson_edit_url)
        .acting_as(&member)
        .json(lesson_body(
            lesson_active.id,
            "Member edit",
            Some("Editable access objective"),
            Some(lesson_source_row.revision),
            lesson_input("MEMBER_EDIT"),
        ))
        .await
        .assert_status(404);
    let disabled_lessons = disabled_knowledge_app();
    disabled_lessons
        .post(lesson_url)
        .acting_as(&admin)
        .json(lesson_body(
            lesson_active.id,
            "Disabled lesson",
            Some("Disabled lesson objective"),
            None,
            lesson_input("DISABLED"),
        ))
        .await
        .assert_status(404);
    disabled_lessons
        .patch(&lesson_edit_url)
        .acting_as(&admin)
        .json(lesson_body(
            lesson_active.id,
            "Disabled edit",
            Some("Editable access objective"),
            Some(lesson_source_row.revision),
            lesson_input("DISABLED_EDIT"),
        ))
        .await
        .assert_status(404);
    app.post(lesson_url)
        .acting_as(&admin)
        .json(lesson_body(
            lesson_pending.id,
            "Pending subject lesson",
            Some("Pending subject objective"),
            None,
            lesson_input("PENDING"),
        ))
        .await
        .assert_status(404);
    app.post(lesson_url)
        .acting_as(&admin)
        .json(lesson_body(
            lesson_archived_subject.id,
            "Archived subject lesson",
            Some("Archived subject objective"),
            None,
            lesson_input("ARCHIVED_SUBJECT"),
        ))
        .await
        .assert_status(404);
    app.patch(&lesson_edit_url)
        .acting_as(&admin)
        .json(lesson_body(
            lesson_pending.id,
            "Move to pending",
            Some("Editable access objective"),
            Some(lesson_source_row.revision),
            lesson_input("MOVE_PENDING"),
        ))
        .await
        .assert_status(404);
    app.patch(&lesson_edit_url)
        .acting_as(&admin)
        .json(lesson_body(
            lesson_archived_subject.id,
            "Move to archived",
            Some("Editable access objective"),
            Some(lesson_source_row.revision),
            lesson_input("MOVE_ARCHIVED"),
        ))
        .await
        .assert_status(404);
    assert_eq!(chapter_rows(&app, lesson_active.id).await?, rows_before_unauthorized);
    assert_eq!(
        db::table("knowledge_chapters")
            .filter(db::col("topic_id").eq(lesson_pending.id))
            .count()
            .await?,
        0
    );
    assert_eq!(
        db::table("knowledge_chapters")
            .filter(db::col("topic_id").eq(lesson_archived_subject.id))
            .count()
            .await?,
        1
    );

    let mut unknown_lesson = lesson_body(
        lesson_active.id,
        "Unknown lesson",
        Some("Unknown lesson objective"),
        None,
        lesson_input("UNKNOWN"),
    );
    unknown_lesson["unexpected"] = json!(true);
    app.post(lesson_url)
        .acting_as(&admin)
        .json(unknown_lesson)
        .await
        .assert_status(422)
        .assert_invalid(&["unexpected"]);
    app.patch(format!("/admin/knowledge-vault/lessons/{}", lesson_outline.id))
        .acting_as(&admin)
        .json(lesson_body(
            lesson_active.id,
            "Outline edit",
            Some("Editable access objective"),
            Some(lesson_outline.revision),
            lesson_input("OUTLINE"),
        ))
        .await
        .assert_status(422)
        .assert_invalid(&["revision"]);
    app.patch("/admin/knowledge-vault/lessons/999999")
        .acting_as(&admin)
        .json(lesson_body(
            lesson_active.id,
            "Missing lesson",
            Some("Missing lesson objective"),
            Some(1),
            lesson_input("MISSING"),
        ))
        .await
        .assert_status(404);
    app.patch(&lesson_edit_url)
        .acting_as(&admin)
        .json(lesson_body(
            lesson_active.id,
            "Missing revision",
            Some("Editable access objective"),
            None,
            lesson_input("MISSING_REVISION"),
        ))
        .await
        .assert_status(422)
        .assert_invalid(&["revision"]);
    app.patch(&lesson_edit_url)
        .acting_as(&admin)
        .json(lesson_body(
            lesson_active.id,
            "Stale revision",
            Some("Editable access objective"),
            Some(lesson_source_row.revision - 1),
            lesson_input("STALE_REVISION"),
        ))
        .await
        .assert_status(422)
        .assert_invalid(&["revision"]);
    app.patch(&lesson_edit_url)
        .acting_as(&admin)
        .json(lesson_body(
            lesson_active.id,
            "Objective change",
            Some("Different objective"),
            Some(lesson_source_row.revision),
            lesson_input("OBJECTIVE_CHANGE"),
        ))
        .await
        .assert_status(422)
        .assert_invalid(&["objective"]);
    app.patch(format!("/admin/knowledge-vault/lessons/{}", archived_source_lesson.id))
        .acting_as(&admin)
        .json(lesson_body(
            lesson_active.id,
            "Archived source",
            Some("Archived source objective"),
            Some(archived_source_before.revision),
            lesson_input("ARCHIVED_SOURCE_BODY"),
        ))
        .await
        .assert_status(422)
        .assert_invalid(&["revision"]);
    assert_eq!(chapter_rows(&app, lesson_active.id).await?, rows_before_unauthorized);
    assert_eq!(
        chapter_row(&app, lesson_archived_subject.id, &key("Archived source objective")).await?,
        archived_source_before
    );
    assert_eq!(KnowledgeChapter::find_or_fail(lesson_outline.id).await?.revision, 1);

    app.post(lesson_url)
        .acting_as(&admin)
        .json(lesson_body(
            lesson_active.id,
            "Access created lesson",
            Some("Access created objective"),
            None,
            lesson_input("ACCESS_CREATED_BODY"),
        ))
        .await
        .assert_redirect();
    let created_access_lesson = chapter_row(&app, lesson_active.id, &key("Access created objective")).await?;
    assert_eq!(created_access_lesson.authorship, "manual");
    app.patch(&lesson_edit_url)
        .acting_as(&admin)
        .json(lesson_body(
            lesson_active.id,
            "Edited access lesson",
            Some("Editable access objective"),
            Some(lesson_source_row.revision),
            lesson_input("ACCESS_EDITED_BODY"),
        ))
        .await
        .assert_redirect();
    let edited_access_lesson = chapter_row(&app, lesson_active.id, &key("Editable access objective")).await?;
    assert_eq!(edited_access_lesson.title.as_deref(), Some("Edited access lesson"));
    assert_eq!(edited_access_lesson.authorship, "edited_generated");
    assert_eq!(edited_access_lesson.revision, lesson_source_row.revision + 1);
    assert_eq!(stored_lesson(&edited_access_lesson).solution, "ACCESS_EDITED_BODY");

    let provider_calls = http.sent().len();
    assert_eq!(provider_calls, 0);
    Ok(())
}

#[cfg(not(feature = "standalone"))]
async fn indexed_job(catalog: &Catalog, job: &JobPayload, url: &str) -> laravel::Result<(Pipeline, Scan)> {
    let (pipeline, scan) = evaluated_job(job, url).await?;
    knowledge_actions::replace(catalog, &pipeline, &scan, job, Some(&[]), true).await?;
    Ok((pipeline, scan))
}

#[cfg(not(feature = "standalone"))]
fn job_with_company(company: Option<&str>, title: Option<&str>, description: Option<&str>) -> JobPayload {
    let mut job = knowledge_job(title, description);
    job.company = company.map(str::to_string);
    job
}

#[cfg(not(feature = "standalone"))]
fn topics_prop(page: &laravel::inertia::AssertablePage) -> Vec<serde_json::Value> {
    page.page()
        .props
        .get("topics")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default()
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_pages_counts(app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let admin = User::factory().admin().create().await?;
    let rust_id = catalog.lookup("Rust").unwrap().id;

    let platform = job_with_company(
        Some("Acme"),
        Some("Platform Engineer"),
        Some("Rust or Go required. K8s is a plus."),
    );
    indexed_job(&catalog, &platform, "https://example.org/jobs/pages-platform").await?;
    let backend = job_with_company(
        Some("Acme"),
        Some("Backend Engineer"),
        Some("Rust required. Mentor junior engineers."),
    );
    indexed_job(&catalog, &backend, "https://example.org/jobs/pages-backend").await?;
    let systems = job_with_company(
        Some("Cedar"),
        Some("Systems Engineer"),
        Some("Rust required. Kubernetes (K8s) required. No prior Go experience necessary."),
    );
    indexed_job(&catalog, &systems, "https://example.org/jobs/pages-systems").await?;

    let index_response = app.get("/admin/knowledge-vault").acting_as(&admin).await;
    let index_page = index_response.assert_ok().assert_inertia();
    assert_eq!(index_page.page().component.as_str(), "admin/Knowledge/Index");
    index_page
        .equals("topics.0.name", "Rust")
        .equals("topics.0.counts.postings", 3)
        .equals("topics.0.counts.companies", 2)
        .equals("topics.0.counts.required", 2)
        .equals("topics.0.counts.alternative", 1)
        .equals("topics.0.counts.preferred", 0)
        .equals("topics.0.counts.responsibility", 0)
        .equals("filters.scope", "demand")
        .equals("pagination.page", 1);

    let show_response = app
        .get(format!("/admin/knowledge-vault/topics/{rust_id}"))
        .acting_as(&admin)
        .await;
    let page = show_response.assert_ok().assert_inertia();
    assert_eq!(page.page().component.as_str(), "admin/Knowledge/Show");
    let nav = |page: &laravel::inertia::AssertablePage| -> Vec<(String, u64)> {
        page.page().props["navigation"]["categories"]
            .as_array()
            .unwrap()
            .iter()
            .find(|category| category["name"] == "Languages")
            .unwrap()["topics"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|topic| Some((topic["name"].as_str()?.to_string(), topic["postings"].as_u64()?)))
            .collect()
    };
    let index_page = app
        .get("/admin/knowledge-vault")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let show_page = app
        .get(format!("/admin/knowledge-vault/topics/{rust_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let filtered_page = app
        .get("/admin/knowledge-vault?company=ACME&role=backend")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let suggestions_page = app
        .get("/admin/knowledge-vault/suggestions")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let searched_page = app
        .get("/admin/knowledge-vault?q=go&category=Infrastructure")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let category_names: Vec<_> = index_page.page().props["navigation"]["categories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|category| category["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        category_names,
        [
            "Languages",
            "Frameworks and runtimes",
            "Databases",
            "Infrastructure",
            "Engineering practices",
            "Professional skills"
        ]
    );
    let expected = |rust: u64, go: u64| -> Vec<(String, u64)> {
        let mut rows = vec![
            ("Rust", rust),
            ("Go", go),
            ("Async programming", 0),
            ("C", 0),
            ("C#", 0),
            ("C++", 0),
            ("Java", 0),
            ("JavaScript", 0),
            ("Lifetimes", 0),
            ("Ownership", 0),
            ("Python", 0),
            ("Python fundamentals", 0),
            ("R", 0),
        ];
        rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        rows.into_iter()
            .map(|(name, count)| (name.to_string(), count))
            .collect()
    };
    for (page, expected) in [
        (&index_page, expected(3, 1)),
        (&show_page, expected(3, 1)),
        (&filtered_page, expected(1, 0)),
        (&suggestions_page, expected(3, 1)),
        (&searched_page, expected(3, 1)),
    ] {
        assert_eq!(nav(page), expected);
    }
    page.equals("topic.name", "Rust")
        .equals("topic.counts.postings", 3)
        .equals("topic.counts.companies", 2)
        .equals("topic.counts.required", 2)
        .equals("topic.counts.alternative", 1)
        .has_count("evidence.data", 3)
        .has_count("paths", 0)
        .has_count("resources", 3);

    let filtered = app
        .get("/admin/knowledge-vault?q=rust&company=ACME&role=backend")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    filtered
        .has_count("topics", 1)
        .equals("topics.0.name", "Rust")
        .equals("topics.0.counts.postings", 1)
        .equals("topics.0.counts.companies", 1);
    let filtered_show = app
        .get(format!(
            "/admin/knowledge-vault/topics/{rust_id}?company=ACME&role=backend"
        ))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    filtered_show
        .equals("topic.counts.postings", 1)
        .equals("topic.counts.companies", 1)
        .equals("topic.counts.required", 1)
        .equals("topic.counts.alternative", 0)
        .has_count("evidence.data", 1)
        .equals("evidence.data.0.company", "Acme")
        .equals("evidence.data.0.title", "Backend Engineer")
        .equals("evidence.data.0.intent", "required");
    assert_eq!(nav(&filtered_show), expected(1, 0));

    let missing_company = job_with_company(None, Some("Backend Engineer"), Some("Rust required."));
    indexed_job(
        &catalog,
        &missing_company,
        "https://example.org/jobs/pages-missing-company",
    )
    .await?;
    let page = app
        .get("/admin/knowledge-vault")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    page.equals("topics.0.name", "Rust")
        .equals("topics.0.counts.postings", 4)
        .equals("topics.0.counts.companies", 2);

    let preview = app
        .get(format!("/admin/knowledge-vault/topics/{rust_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    preview
        .has_count("evidence.data", 3)
        .equals("topic.counts.postings", 4)
        .equals("pagination.total", 4);
    let preview_scroll = preview
        .page()
        .metadata
        .scroll_props
        .get("evidence")
        .expect("evidence scroll metadata");
    assert_eq!(preview_scroll.metadata.page_name, "cursor");
    let next_cursor = preview_scroll
        .metadata
        .next_page
        .as_ref()
        .and_then(serde_json::Value::as_str)
        .expect("next cursor for the remaining posting")
        .to_string();
    let version = preview.page().version.clone();
    let remaining_preview = app
        .get(format!("/admin/knowledge-vault/topics/{rust_id}?cursor={next_cursor}"))
        .header("x-inertia", "true")
        .header("x-inertia-version", &version)
        .header("x-inertia-partial-component", "admin/Knowledge/Show")
        .header("x-inertia-partial-data", "evidence")
        .header("x-inertia-infinite-scroll-merge-intent", "append")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    remaining_preview
        .has_count("evidence.data", 1)
        .missing("navigation")
        .missing("topic");
    assert!(
        remaining_preview
            .page()
            .metadata
            .scroll_props
            .get("evidence")
            .is_some_and(|scroll| scroll.metadata.next_page.is_none())
    );

    for index in 0..22 {
        let job = job_with_company(Some("Acme"), Some("Backend Engineer"), Some("Rust required."));
        indexed_job(
            &catalog,
            &job,
            &format!("https://example.org/jobs/pages-paginated-{index}"),
        )
        .await?;
    }
    let first_page = app
        .get(format!("/admin/knowledge-vault/topics/{rust_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    first_page
        .has_count("evidence.data", 3)
        .equals("pagination.page", 1)
        .equals("pagination.per_page", 25)
        .equals("pagination.total", 26)
        .equals("pagination.last_page", 2);
    let first_scroll = first_page
        .page()
        .metadata
        .scroll_props
        .get("evidence")
        .expect("first scroll metadata");
    let next_cursor = first_scroll
        .metadata
        .next_page
        .as_ref()
        .and_then(serde_json::Value::as_str)
        .expect("next cursor after the preview")
        .to_string();
    let version = first_page.page().version.clone();
    let second_page = app
        .get(format!("/admin/knowledge-vault/topics/{rust_id}?cursor={next_cursor}"))
        .header("x-inertia", "true")
        .header("x-inertia-version", &version)
        .header("x-inertia-partial-component", "admin/Knowledge/Show")
        .header("x-inertia-partial-data", "evidence")
        .header("x-inertia-infinite-scroll-merge-intent", "append")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    second_page
        .has_count("evidence.data", 23)
        .missing("navigation")
        .missing("topic")
        .missing("pagination");
    let second_scroll = second_page
        .page()
        .metadata
        .scroll_props
        .get("evidence")
        .expect("second scroll metadata");
    assert!(second_scroll.metadata.next_page.is_none());
    let first_ids: HashSet<i64> = first_page.page().props["evidence"]["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["pipeline_id"].as_i64().unwrap())
        .collect();
    let second_ids: HashSet<i64> = second_page.page().props["evidence"]["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["pipeline_id"].as_i64().unwrap())
        .collect();
    assert_eq!(first_ids.len(), 3);
    assert_eq!(second_ids.len(), 23);
    assert!(first_ids.is_disjoint(&second_ids));
    let legacy_page = app
        .get(format!("/admin/knowledge-vault/topics/{rust_id}?page=2"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    legacy_page
        .has_count("evidence.data", 1)
        .equals("pagination.page", 2)
        .equals("pagination.total", 26)
        .equals("pagination.last_page", 2);

    let version = legacy_page.page().version.clone();
    let partial_multi = app
        .get(format!("/admin/knowledge-vault/topics/{rust_id}"))
        .header("x-inertia", "true")
        .header("x-inertia-version", &version)
        .header("x-inertia-partial-component", "admin/Knowledge/Show")
        .header("x-inertia-partial-data", "evidence,topic")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    partial_multi
        .has_count("evidence.data", 3)
        .equals("topic.name", "Rust")
        .missing("navigation");
    let wrong_component = app
        .get(format!("/admin/knowledge-vault/topics/{rust_id}"))
        .header("x-inertia", "true")
        .header("x-inertia-version", &version)
        .header("x-inertia-partial-component", "admin/Knowledge/Index")
        .header("x-inertia-partial-data", "evidence")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    wrong_component
        .has_count("evidence.data", 3)
        .equals("topic.name", "Rust")
        .has_count("navigation.categories", 6);

    for index in 0..25 {
        let job = job_with_company(Some("Acme"), Some("Backend Engineer"), Some("Rust required."));
        indexed_job(
            &catalog,
            &job,
            &format!("https://example.org/jobs/pages-legacy-{index}"),
        )
        .await?;
    }
    let legacy_second = app
        .get(format!("/admin/knowledge-vault/topics/{rust_id}?page=2"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    legacy_second
        .has_count("evidence.data", 25)
        .equals("pagination.total", 51)
        .equals("pagination.last_page", 3);
    let legacy_scroll = legacy_second
        .page()
        .metadata
        .scroll_props
        .get("evidence")
        .expect("legacy scroll metadata");
    assert_eq!(legacy_scroll.metadata.next_page, Some(json!(3)));
    let legacy_third = app
        .get(format!("/admin/knowledge-vault/topics/{rust_id}?page=3"))
        .header("x-inertia", "true")
        .header("x-inertia-version", legacy_second.page().version.clone())
        .header("x-inertia-partial-component", "admin/Knowledge/Show")
        .header("x-inertia-partial-data", "evidence")
        .header("x-inertia-infinite-scroll-merge-intent", "append")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    legacy_third
        .has_count("evidence.data", 1)
        .missing("navigation")
        .missing("topic");
    let legacy_second_ids: HashSet<i64> = legacy_second.page().props["evidence"]["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["pipeline_id"].as_i64().unwrap())
        .collect();
    let legacy_third_ids: HashSet<i64> = legacy_third.page().props["evidence"]["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["pipeline_id"].as_i64().unwrap())
        .collect();
    assert!(legacy_second_ids.is_disjoint(&legacy_third_ids));

    for index in 0..26 {
        create!(KnowledgeTopic {
            name: format!("Paged {index:02}"),
            category_id: category_id("Other").await,
            status: TopicStatus::Accepted,
        })
        .await?;
    }
    let topics_page_one = app
        .get("/admin/knowledge-vault?scope=all&q=paged")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    topics_page_one
        .has_count("topics", 25)
        .equals("pagination.page", 1)
        .equals("pagination.total", 26)
        .equals("pagination.last_page", 2)
        .equals("topics.0.counts.postings", 0);
    let topics_page_two = app
        .get("/admin/knowledge-vault?scope=all&q=paged&page=2")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    topics_page_two
        .has_count("topics", 1)
        .equals("pagination.page", 2)
        .equals("pagination.total", 26);

    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_pages_privacy_and_scope(app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let admin = User::factory().admin().create().await?;
    let member = User::factory().create().await?;
    let rust_id = catalog.lookup("Rust").unwrap().id;

    let rust_job = job_with_company(Some("Acme"), Some("Platform Engineer"), Some("Rust required."));
    let (rust_pipeline, rust_scan) = evaluated_job_with_requirements(
        &rust_job,
        "https://example.org/jobs/pages-rust",
        vec![RequirementMatch {
            requirement: "Rust".into(),
            importance: Importance::Critical,
            matched: Match::Strong,
            evidence: "cv-evidence-canary".into(),
        }],
    )
    .await?;
    knowledge_actions::replace(&catalog, &rust_pipeline, &rust_scan, &rust_job, Some(&[]), true).await?;

    let kube_job = job_with_company(
        Some("Cedar"),
        Some("Systems Engineer"),
        Some("K8s and Kubernetes required."),
    );
    indexed_job(&catalog, &kube_job, "https://example.org/jobs/pages-kube").await?;

    let mut pending_job = job_with_company(
        Some("Acme"),
        Some("Platform Engineer"),
        Some("Experience with OpenTofu is a plus."),
    );
    pending_job.raw_text = "raw-raw-canary".into();
    pending_job.extra.insert("secret_extra".into(), json!("extra-canary"));
    let observation = [Observation {
        term: "OpenTofu".into(),
        category: "Infrastructure".into(),
        intent: Intent::Preferred,
        evidence: "Experience with OpenTofu is a plus.".into(),
    }];
    let (pending_pipeline, pending_scan) =
        evaluated_job(&pending_job, "https://example.org/jobs/pages-pending").await?;
    knowledge_actions::replace(
        &catalog,
        &pending_pipeline,
        &pending_scan,
        &pending_job,
        Some(&observation),
        true,
    )
    .await?;

    let alias_page = app
        .get("/admin/knowledge-vault?q=k8s")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    alias_page.equals("topics.0.name", "Kubernetes").has_count("topics", 1);
    let kube_topics = topics_prop(&alias_page);
    assert_eq!(
        kube_topics.iter().filter(|topic| topic["name"] == "Kubernetes").count(),
        1
    );

    let kube_id = catalog.lookup("Kubernetes").unwrap().id;
    let kube_show = app
        .get(format!("/admin/knowledge-vault/topics/{kube_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    kube_show.has_count("evidence.data", 1);

    let all_postgres = app
        .get("/admin/knowledge-vault?scope=all&q=postgres")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    all_postgres
        .has_count("topics", 1)
        .equals("topics.0.name", "PostgreSQL")
        .equals("topics.0.counts.postings", 0)
        .equals("topics.0.counts.companies", 0);
    let demand_postgres = app
        .get("/admin/knowledge-vault?q=postgres")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    demand_postgres.has_count("topics", 0);

    for url in [
        "/admin/knowledge-vault?q=opentofu",
        "/admin/knowledge-vault?scope=all&q=opentofu",
    ] {
        let pending_search = app.get(url).acting_as(&admin).await.assert_ok().assert_inertia();
        pending_search.has_count("topics", 0);
    }
    let suggestions = app
        .get("/admin/knowledge-vault/suggestions")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    assert_eq!(suggestions.page().component.as_str(), "admin/Knowledge/Suggestions");
    suggestions.has_count("categories", 7);
    suggestions
        .equals("pending_count", 1)
        .has_count("suggestions", 1)
        .equals("suggestions.0.name", "OpenTofu")
        .equals("suggestions.0.category", "Infrastructure")
        .equals("suggestions.0.counts.postings", 1)
        .equals("suggestions.0.decisions", json!(["accept", "merge", "dismiss"]));

    let search = app
        .get("/admin/knowledge-vault?q=zzzzznomatch")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    search.has_count("topics", 0).equals("pagination.total", 0);
    let empty_search = app
        .get("/admin/knowledge-vault?q=")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    assert!(!topics_prop(&empty_search).is_empty());
    empty_search.equals("filters.q", "");

    app.get("/admin/knowledge-vault")
        .await
        .assert_redirect_to("/admin/login");
    app.get("/admin/knowledge-vault/suggestions")
        .await
        .assert_redirect_to("/admin/login");
    app.get(format!("/admin/knowledge-vault/topics/{rust_id}"))
        .await
        .assert_redirect_to("/admin/login");

    app.get("/admin/knowledge-vault")
        .acting_as(&member)
        .await
        .assert_status(404);
    app.get("/admin/knowledge-vault/suggestions")
        .acting_as(&member)
        .await
        .assert_status(404);
    app.get(format!("/admin/knowledge-vault/topics/{rust_id}"))
        .acting_as(&member)
        .await
        .assert_status(404);
    app.get("/admin/knowledge-vault/topics/999999999")
        .acting_as(&admin)
        .await
        .assert_status(404);

    let disabled = disabled_knowledge_app();
    disabled
        .get("/admin/knowledge-vault")
        .acting_as(&admin)
        .await
        .assert_status(404);
    disabled
        .get("/admin/login")
        .await
        .assert_ok()
        .assert_inertia()
        .equals("knowledge_vault", false);

    app.get("/admin")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("knowledge_vault", true);
    app.get("/admin")
        .acting_as(&member)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("knowledge_vault", false);
    app.get("/admin/login")
        .await
        .assert_ok()
        .assert_inertia()
        .equals("knowledge_vault", false);

    for path in [
        "/admin/knowledge-vault".to_string(),
        format!("/admin/knowledge-vault/topics/{rust_id}"),
        format!("/admin/knowledge-vault/topics/{kube_id}"),
        "/admin/knowledge-vault/suggestions".to_string(),
    ] {
        let response = app.get(&path).acting_as(&admin).await.assert_ok().assert_inertia();
        let serialized_props = serde_json::to_string(&response.page().props)?;
        assert!(!serialized_props.contains("cv-evidence-canary"), "{path}");
        assert!(!serialized_props.contains("raw-raw-canary"), "{path}");
        assert!(!serialized_props.contains("extra-canary"), "{path}");
    }

    Pipeline::find_or_fail(pending_pipeline.id).await?.delete().await?;
    let page = app
        .get("/admin/knowledge-vault/suggestions")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    page.equals("pending_count", 0).has_count("suggestions", 0);

    let index_remaining = app
        .get("/admin/knowledge-vault")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    index_remaining.equals("remaining", 0).equals("pending_count", 0);

    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_pages_boundaries(app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let admin = User::factory().admin().create().await?;

    let unicode_job = job_with_company(
        Some("  Äcme  GmbH "),
        Some("SENIOR   ÉCOLE ENGINEER"),
        Some("Rust required."),
    );
    indexed_job(&catalog, &unicode_job, "https://example.org/jobs/pages-unicode").await?;
    let backend_job = job_with_company(Some("Acme"), Some("Backend Engineer"), Some("Rust required."));
    indexed_job(
        &catalog,
        &backend_job,
        "https://example.org/jobs/pages-boundary-backend",
    )
    .await?;

    let lenient = app
        .get("/admin/knowledge-vault?scope=bogus&page=abc")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    lenient.equals("filters.scope", "demand").equals("pagination.page", 1);

    let unicode_filter = app
        .get("/admin/knowledge-vault?company=%C3%84cme%20%20GmbH&role=%C3%89COLE&page=0")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    unicode_filter
        .has_count("topics", 1)
        .equals("topics.0.name", "Rust")
        .equals("topics.0.counts.postings", 1)
        .equals("topics.0.counts.companies", 1)
        .equals("filters.company", "Äcme  GmbH")
        .equals("filters.role", "ÉCOLE")
        .equals("pagination.page", 1);

    let case_filter = app
        .get("/admin/knowledge-vault?company=ACME&role=BACKEND")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    case_filter
        .equals("topics.0.counts.postings", 1)
        .equals("topics.0.counts.companies", 1);

    for query in ["%25", "_", "rust%25"] {
        let page = app
            .get(format!("/admin/knowledge-vault?q={query}"))
            .acting_as(&admin)
            .await
            .assert_ok()
            .assert_inertia();
        page.has_count("topics", 0);
    }

    let docker_job = job_with_company(Some("Acme"), Some("Platform Engineer"), Some("Docker required."));
    let (docker_pipeline, _) = indexed_job(&catalog, &docker_job, "https://example.org/jobs/pages-docker").await?;
    let docker_id = catalog.lookup("Docker").unwrap().id;
    let decision = "excluded";
    let pipeline_id = docker_pipeline.id;
    let topic_id = docker_id;
    db::query!(
        "UPDATE knowledge_topic_pipeline SET decision = {decision} WHERE pipeline_id = {pipeline_id} AND topic_id = {topic_id}"
    )
    .update()
    .await?;
    let docker_show = app
        .get(format!("/admin/knowledge-vault/topics/{docker_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    docker_show
        .equals("topic.counts.postings", 0)
        .has_count("evidence.data", 0);
    let docker_demand = app
        .get("/admin/knowledge-vault?q=docker")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    docker_demand.has_count("topics", 0);
    let docker_all = app
        .get("/admin/knowledge-vault?scope=all&q=docker")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    docker_all.has_count("topics", 1).equals("topics.0.counts.postings", 0);

    let go_job = job_with_company(Some("Acme"), Some("Backend Engineer"), Some("Go"));
    let (go_pipeline, _) = indexed_job(&catalog, &go_job, "https://example.org/jobs/pages-go").await?;
    let go_id = catalog.lookup("Go").unwrap().id;
    let go_extraction = extraction_for(go_pipeline.id).await?.unwrap();
    let go_show = app
        .get(format!("/admin/knowledge-vault/topics/{go_id}?page=0"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    go_show
        .equals("topic.counts.postings", 0)
        .equals("pagination.page", 1)
        .has_count("evidence.data", 0);
    knowledge_actions::resolve(
        go_id,
        go_pipeline.id,
        go_extraction.id,
        knowledge_actions::Decision::Required,
    )
    .await?;
    let go_resolved = app
        .get(format!("/admin/knowledge-vault/topics/{go_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    go_resolved
        .equals("topic.counts.postings", 1)
        .equals("topic.counts.required", 1)
        .has_count("evidence.data", 1)
        .equals("evidence.data.0.intent", "required");

    let cpp_job = job_with_company(
        Some("Acme"),
        Some("Systems Engineer"),
        Some("Requirements:\n• C++17 or C# required"),
    );
    indexed_job(&catalog, &cpp_job, "https://example.org/jobs/pages-cpp").await?;
    let cpp_id = catalog.lookup("C++").unwrap().id;
    let cpp_show = app
        .get(format!("/admin/knowledge-vault/topics/{cpp_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let props = cpp_show.page().props.clone();
    let passage = &props["evidence"]["data"][0]["passages"][0];
    assert_eq!(
        passage
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<HashSet<_>>(),
        HashSet::from(["heading", "quote", "version", "group"])
    );
    assert_eq!(passage["heading"], json!("Requirements:"));
    assert_eq!(passage["quote"], json!("C++17 or C# required"));
    assert_eq!(passage["version"], json!("17"));
    assert_eq!(passage["group"], json!("C++17 or C#"));
    let serialized = serde_json::to_string(&props)?;
    for forbidden in ["excerpt", "span", "payload", "evaluation", "claims", "raw_text"] {
        assert!(!serialized.contains(forbidden), "{forbidden}");
    }

    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_pages_suggestions(app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let admin = User::factory().admin().create().await?;
    let go_id = catalog.lookup("Go").unwrap().id;

    for (index, company) in ["Acme", "Globex"].into_iter().enumerate() {
        let job = job_with_company(
            Some(company),
            Some("Platform Engineer"),
            Some("Experience with OpenTofu is a plus."),
        );
        let observation = [Observation {
            term: "OpenTofu".into(),
            category: "Infrastructure".into(),
            intent: Intent::Preferred,
            evidence: "Experience with OpenTofu is a plus.".into(),
        }];
        let (pipeline, scan) = evaluated_job(&job, &format!("https://example.org/jobs/pages-suggest-{index}")).await?;
        knowledge_actions::replace(&catalog, &pipeline, &scan, &job, Some(&observation), true).await?;
    }
    let open_tofu = KnowledgeTopic::first_where(KnowledgeTopic::name.eq("OpenTofu"))
        .await?
        .expect("OpenTofu suggestion");

    let page = app
        .get("/admin/knowledge-vault/suggestions")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    page.equals("pending_count", 1)
        .has_count("suggestions", 1)
        .equals("suggestions.0.id", open_tofu.id)
        .equals("suggestions.0.name", "OpenTofu")
        .equals("suggestions.0.category", "Infrastructure")
        .equals("suggestions.0.counts.postings", 2)
        .equals("suggestions.0.counts.companies", 2)
        .equals("suggestions.0.counts.preferred", 2)
        .equals("suggestions.0.excerpts.0.quote", "Experience with OpenTofu is a plus.")
        .equals("suggestions.0.excerpts.0.intent", "preferred");

    let search = app
        .get("/admin/knowledge-vault/suggestions?q=kubernetes")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    search
        .has_count("merge_targets", 1)
        .equals("merge_targets.0.name", "Kubernetes");
    let alias_search = app
        .get("/admin/knowledge-vault/suggestions?q=k8s&category=Other&role=Dev&company=Acme&scope=all")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    alias_search
        .equals("filters.category", "")
        .equals("filters.role", "")
        .equals("filters.company", "")
        .equals("filters.scope", "demand")
        .has_count("merge_targets", 1)
        .equals("merge_targets.0.name", "Kubernetes");

    let go_job = job_with_company(Some("Acme"), Some("Backend Engineer"), Some("Go"));
    let (go_pipeline, _) = indexed_job(&catalog, &go_job, "https://example.org/jobs/pages-suggest-go").await?;
    let go_extraction = extraction_for(go_pipeline.id).await?.unwrap();
    let with_dispute = app
        .get("/admin/knowledge-vault/suggestions")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    with_dispute
        .equals("pending_count", 2)
        .has_count("suggestions", 1)
        .has_count("disputes", 1)
        .equals("disputes.0.topic_id", go_id)
        .equals("disputes.0.pipeline_id", go_pipeline.id)
        .equals("disputes.0.extraction_id", go_extraction.id)
        .equals("disputes.0.intent", "review")
        .equals(
            "disputes.0.decisions",
            json!(["required", "alternative", "preferred", "responsibility", "excluded"]),
        )
        .equals("disputes.0.excerpts.0.quote", "Go");

    knowledge_actions::resolve(
        go_id,
        go_pipeline.id,
        go_extraction.id,
        knowledge_actions::Decision::Preferred,
    )
    .await?;
    let resolved = app
        .get("/admin/knowledge-vault/suggestions")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    resolved.equals("pending_count", 1).has_count("disputes", 0);
    let go_counts = app
        .get("/admin/knowledge-vault?q=go")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    go_counts
        .has_count("topics", 1)
        .equals("topics.0.name", "Go")
        .equals("topics.0.counts.postings", 1)
        .equals("topics.0.counts.preferred", 1);

    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_pages_stale_extraction_state(app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let admin = User::factory().admin().create().await?;
    let rust_id = catalog.lookup("Rust").unwrap().id;
    let job = job_with_company(
        Some("Acme"),
        Some("Platform Engineer"),
        Some("Rust required. Experience with OpenTofu is a plus."),
    );
    let observation = [Observation {
        term: "OpenTofu".into(),
        category: "Infrastructure".into(),
        intent: Intent::Preferred,
        evidence: "Experience with OpenTofu is a plus.".into(),
    }];
    let (pipeline, scan) = evaluated_job(&job, "https://example.org/jobs/pages-stale-state").await?;
    knowledge_actions::replace(&catalog, &pipeline, &scan, &job, Some(&observation), true).await?;

    let index_links = app
        .get("/admin/knowledge-vault?q=rust")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    index_links
        .has_count("topics", 1)
        .equals("topics.0.counts.postings", 1)
        .equals("remaining", 0)
        .equals("pending_count", 1);
    let show_links = app
        .get(format!("/admin/knowledge-vault/topics/{rust_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    show_links
        .has_count("evidence.data", 1)
        .equals("topic.counts.postings", 1);

    let mut extraction = extraction_for(pipeline.id).await?.unwrap();
    let stale_contract = EXTRACTION_CONTRACT - 1;
    update!(extraction {
        contract: stale_contract
    })
    .await?;

    let stale_index = app
        .get("/admin/knowledge-vault?q=rust")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    stale_index
        .has_count("topics", 0)
        .equals("remaining", 1)
        .equals("pending_count", 0);
    let stale_show = app
        .get(format!("/admin/knowledge-vault/topics/{rust_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    stale_show
        .has_count("evidence.data", 0)
        .equals("topic.counts.postings", 0)
        .equals("remaining", 1)
        .equals("pending_count", 0);
    let stale_suggestions = app
        .get("/admin/knowledge-vault/suggestions")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    stale_suggestions
        .has_count("suggestions", 0)
        .equals("pending_count", 0)
        .equals("remaining", 1);

    update!(extraction {
        contract: EXTRACTION_CONTRACT
    })
    .await?;
    let restored = app
        .get("/admin/knowledge-vault/suggestions")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    restored
        .has_count("suggestions", 1)
        .equals("pending_count", 1)
        .equals("remaining", 0);
    let restored_index = app
        .get("/admin/knowledge-vault?q=rust")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    restored_index
        .has_count("topics", 1)
        .equals("topics.0.counts.postings", 1)
        .equals("remaining", 0);

    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_pages_independent_dispute_pagination(app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let admin = User::factory().admin().create().await?;

    for index in 0..26 {
        let description = format!("Tool {index:02} required.");
        let job = job_with_company(Some("Acme"), Some("Platform Engineer"), Some(&description));
        let observations = [Observation {
            term: format!("Tool {index:02}"),
            category: "Other".into(),
            intent: Intent::Required,
            evidence: description.clone(),
        }];
        let url = format!("https://example.org/jobs/pages-pending-page-{index}");
        let (pipeline, scan) = evaluated_job(&job, &url).await?;
        knowledge_actions::replace(&catalog, &pipeline, &scan, &job, Some(&observations), true).await?;
    }
    for index in 0..26 {
        let job = job_with_company(Some("Acme"), Some("Backend Engineer"), Some("Go"));
        let url = format!("https://example.org/jobs/pages-dispute-page-{index}");
        indexed_job(&catalog, &job, &url).await?;
    }

    let suggestions_page_two = app
        .get("/admin/knowledge-vault/suggestions?page=2")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    suggestions_page_two
        .equals("pending_count", 52)
        .has_count("suggestions", 1)
        .equals("pagination.page", 2)
        .equals("pagination.total", 26)
        .equals("pagination.last_page", 2)
        .has_count("disputes", 25)
        .equals("dispute_pagination.page", 1)
        .equals("dispute_pagination.total", 26)
        .equals("dispute_pagination.last_page", 2);

    let disputes_page_two = app
        .get("/admin/knowledge-vault/suggestions?dispute_page=2")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    disputes_page_two
        .equals("pending_count", 52)
        .has_count("suggestions", 25)
        .equals("pagination.page", 1)
        .equals("pagination.total", 26)
        .has_count("disputes", 1)
        .equals("dispute_pagination.page", 2)
        .equals("dispute_pagination.total", 26);

    let both_page_two = app
        .get("/admin/knowledge-vault/suggestions?page=2&dispute_page=2")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    both_page_two
        .equals("pending_count", 52)
        .has_count("suggestions", 1)
        .equals("pagination.page", 2)
        .has_count("disputes", 1)
        .equals("dispute_pagination.page", 2);

    let zero_dispute_page = app
        .get("/admin/knowledge-vault/suggestions?dispute_page=0")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    zero_dispute_page
        .has_count("disputes", 25)
        .equals("dispute_pagination.page", 1);

    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_cleanup_deadlines(app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let admin = User::factory().admin().create().await?;

    app.freeze_second();
    let t = app.scope(async || laravel::now().timestamp().as_second()).await;

    // Two companies discover OpenTofu at `t`, and an ambiguous Go match becomes a review.
    for (index, company) in ["Acme", "Globex"].into_iter().enumerate() {
        let job = job_with_company(
            Some(company),
            Some("Platform Engineer"),
            Some("Experience with OpenTofu is a plus."),
        );
        let observation = [Observation {
            term: "OpenTofu".into(),
            category: "Infrastructure".into(),
            intent: Intent::Preferred,
            evidence: "Experience with OpenTofu is a plus.".into(),
        }];
        let (pipeline, scan) =
            evaluated_job(&job, &format!("https://example.org/jobs/cleanup-deadlines-{index}")).await?;
        knowledge_actions::replace(&catalog, &pipeline, &scan, &job, Some(&observation), true).await?;
    }
    let go_job = job_with_company(Some("Acme"), Some("Backend Engineer"), Some("Go"));
    indexed_job(&catalog, &go_job, "https://example.org/jobs/cleanup-deadlines-go").await?;

    // Distinct jobs 48 hours later move the deadlines forward.
    app.travel(48.hours());
    let later_job = job_with_company(
        Some("Cedar"),
        Some("Platform Engineer"),
        Some("Experience with OpenTofu is a plus."),
    );
    let later_observation = [Observation {
        term: "OpenTofu".into(),
        category: "Infrastructure".into(),
        intent: Intent::Preferred,
        evidence: "Experience with OpenTofu is a plus.".into(),
    }];
    let (later_pipeline, later_scan) =
        evaluated_job(&later_job, "https://example.org/jobs/cleanup-deadlines-later").await?;
    knowledge_actions::replace(
        &catalog,
        &later_pipeline,
        &later_scan,
        &later_job,
        Some(&later_observation),
        true,
    )
    .await?;
    let later_go_job = job_with_company(Some("Globex"), Some("Backend Engineer"), Some("Go"));
    indexed_job(
        &catalog,
        &later_go_job,
        "https://example.org/jobs/cleanup-deadlines-later-go",
    )
    .await?;

    // One second before the original scans expire: both lists still show, the latest scan's
    // deadline tops the pending card, and the earliest expiry is the `t` scan's deadline.
    app.travel(86_399.seconds());
    let page = app
        .get("/admin/knowledge-vault/suggestions")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    page.equals("pending_count", 3)
        .equals("suggestions.0.expires_at", t + 432_000)
        .equals("next_expiry", t + 259_200);

    // At the boundary the `t` scans drop off, leaving the `t + 48h` evidence.
    app.travel(1.seconds());
    let page = app
        .get("/admin/knowledge-vault/suggestions")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    page.equals("pending_count", 2)
        .equals("suggestions.0.counts.postings", 1)
        .has_count("disputes", 1);

    // After the latest deadline both lists empty without any sweep.
    app.travel(172_800.seconds());
    let page = app
        .get("/admin/knowledge-vault/suggestions")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    page.equals("pending_count", 0)
        .has_count("suggestions", 0)
        .has_count("disputes", 0)
        .equals("next_expiry", Option::<i64>::None);

    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_cleanup_replay(app: Application) -> laravel::Result<()> {
    let http = client::fake();
    let catalog = Catalog::load().await?;
    let rust_id = catalog.lookup("Rust").unwrap().id;
    let go_id = catalog.lookup("Go").unwrap().id;

    app.freeze_second();

    // Saved observations: accepted Rust plus a pending OpenTofu subject.
    let obs_job = job_with_company(
        Some("Acme"),
        Some("Platform Engineer"),
        Some("Rust required. Experience with OpenTofu is a plus."),
    );
    let observation = [Observation {
        term: "OpenTofu".into(),
        category: "Infrastructure".into(),
        intent: Intent::Preferred,
        evidence: "Experience with OpenTofu is a plus.".into(),
    }];
    let (obs_pipeline, obs_scan) = evaluated_job(&obs_job, "https://example.org/jobs/cleanup-replay-obs").await?;
    knowledge_actions::replace(&catalog, &obs_pipeline, &obs_scan, &obs_job, Some(&observation), true).await?;
    assert!(
        KnowledgeTopic::first_where(KnowledgeTopic::name.eq("OpenTofu"))
            .await?
            .is_some(),
        "pending OpenTofu from saved observations"
    );

    // Local requirement anchors: a pending "Terraform" subject materialised on reindex.
    let anchor_job = job_with_company(Some("Acme"), Some("Platform Engineer"), Some("Terraform is a plus."));
    let (anchor_pipeline, anchor_scan) = evaluated_job_with_requirements(
        &anchor_job,
        "https://example.org/jobs/cleanup-replay-anchor",
        vec![RequirementMatch {
            requirement: "Terraform".into(),
            importance: Importance::Critical,
            matched: Match::Strong,
            evidence: "Terraform is a plus.".into(),
        }],
    )
    .await?;
    knowledge_actions::replace(&catalog, &anchor_pipeline, &anchor_scan, &anchor_job, None, false).await?;

    // An ambiguous Go match left undecided.
    let go_job = job_with_company(Some("Acme"), Some("Backend Engineer"), Some("Go"));
    let (go_pipeline, go_scan) = evaluated_job(&go_job, "https://example.org/jobs/cleanup-replay-go").await?;
    knowledge_actions::replace(&catalog, &go_pipeline, &go_scan, &go_job, Some(&[]), true).await?;

    // A second Go match carrying a manual decision.
    let decided_go_job = job_with_company(Some("Globex"), Some("Backend Engineer"), Some("Go"));
    let (decided_go_pipeline, decided_go_scan) =
        evaluated_job(&decided_go_job, "https://example.org/jobs/cleanup-replay-go-decided").await?;
    knowledge_actions::replace(
        &catalog,
        &decided_go_pipeline,
        &decided_go_scan,
        &decided_go_job,
        Some(&[]),
        true,
    )
    .await?;
    let decided_go_extraction = extraction_for(decided_go_pipeline.id).await?.unwrap();
    knowledge_actions::resolve(
        go_id,
        decided_go_pipeline.id,
        decided_go_extraction.id,
        knowledge_actions::Decision::Preferred,
    )
    .await?;

    let scores_before = scan_scores().await?;
    let cached_observations = extraction_for(obs_pipeline.id).await?.unwrap().observations.clone();

    // Materialise the local-anchor subject and rebuild every link once.
    let revision = archive_catalog_revision().await?;
    knowledge_actions::start_reindex(revision).await?;
    let (run_id, _, _, _, _) = reindex_state().await?;
    finish_reindex_run(run_id).await?;

    let query = serde_json::from_value(json!({}))?;
    let deadline_before = app::support::knowledge::suggestions(&query).await?.next_expiry;

    // A rescore advances `evaluated_at` but must not move the original deadline.
    for pipeline_id in [
        obs_pipeline.id,
        anchor_pipeline.id,
        go_pipeline.id,
        decided_go_pipeline.id,
    ] {
        db::table("scans")
            .filter(db::col("pipeline_id").eq(pipeline_id))
            .update(laravel::db::values! {
                evaluated_at: laravel::now().plus(1.hours()).timestamp(),
            })
            .await?;
    }
    knowledge_actions::start_reindex(revision).await?;
    let (run_id, _, _, _, _) = reindex_state().await?;
    finish_reindex_run(run_id).await?;

    let deadline_after = app::support::knowledge::suggestions(&query).await?.next_expiry;
    assert_eq!(deadline_after, deadline_before);
    assert!(
        link(&obs_pipeline, rust_id).await?.is_some(),
        "accepted Rust evidence survives"
    );
    assert_eq!(
        link(&decided_go_pipeline, go_id)
            .await?
            .unwrap()
            .join
            .decision
            .as_deref(),
        Some("preferred"),
        "manual decision survives reindexing",
    );
    assert_eq!(
        extraction_for(obs_pipeline.id).await?.unwrap().observations,
        cached_observations
    );
    assert_eq!(scan_scores().await?, scores_before);
    http.assert_sent_count(0);

    // Expire every scan, remove the pending subjects as the sweep would, and replay.
    app.travel(259_201.seconds());
    for topic in KnowledgeTopic::query()
        .filter(KnowledgeTopic::status.eq(TopicStatus::Pending))
        .get()
        .await?
    {
        topic.delete().await?;
    }
    knowledge_actions::start_reindex(revision).await?;
    let (run_id, _, _, _, _) = reindex_state().await?;
    finish_reindex_run(run_id).await?;

    assert_eq!(pending_topic_count().await?, 0);
    assert!(link(&go_pipeline, go_id).await?.is_none(), "no new undecided Go link");
    assert_eq!(
        link(&decided_go_pipeline, go_id)
            .await?
            .unwrap()
            .join
            .decision
            .as_deref(),
        Some("preferred"),
        "manual decision survives expiry replay",
    );

    // A genuinely new scan with identical text can suggest the term again.
    let rediscovery_job = job_with_company(
        Some("Initech"),
        Some("Platform Engineer"),
        Some("Experience with OpenTofu is a plus."),
    );
    let (rediscovery_pipeline, rediscovery_scan) =
        evaluated_job(&rediscovery_job, "https://example.org/jobs/cleanup-replay-rediscovery").await?;
    knowledge_actions::replace(
        &catalog,
        &rediscovery_pipeline,
        &rediscovery_scan,
        &rediscovery_job,
        Some(&observation),
        true,
    )
    .await?;
    assert!(
        KnowledgeTopic::first_where(KnowledgeTopic::name.eq("OpenTofu"))
            .await?
            .is_some()
    );
    assert!(pending_topic_count().await? > 0);

    http.assert_sent_count(0);
    Ok(())
}

#[cfg(not(feature = "standalone"))]
async fn suggest_pending(
    catalog: &Catalog,
    term: &str,
    company: &str,
    url: &str,
) -> laravel::Result<(KnowledgeTopic, Pipeline, Scan)> {
    let description = format!("Experience with {term} is a plus.");
    let job = job_with_company(Some(company), Some("Platform Engineer"), Some(&description));
    let observation = [Observation {
        term: term.to_string(),
        category: "Infrastructure".into(),
        intent: Intent::Preferred,
        evidence: description,
    }];
    let (pipeline, scan) = evaluated_job(&job, url).await?;
    knowledge_actions::replace(catalog, &pipeline, &scan, &job, Some(&observation), true).await?;
    let topic = KnowledgeTopic::first_where(KnowledgeTopic::name.eq(term))
        .await?
        .expect("pending subject");
    Ok((topic, pipeline, scan))
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_cleanup_sweep(app: Application) -> laravel::Result<()> {
    let http = client::fake();
    let catalog = Catalog::load().await?;
    let go_id = catalog.lookup("Go").unwrap().id;

    app.freeze_second();

    // Pre-upgrade backlog: an old pending subject, an old pending orphan, and a
    // pending subject that later gains fresh evidence. Also an unresolved Go
    // review, ordinary Go evidence, an explicit exclusion, an archived subject,
    // a dismissed subject and a chapter-protected pending subject.
    let (old_tool, _old_pipeline, _) = suggest_pending(
        &catalog,
        "OldTool",
        "Acme",
        "https://example.org/jobs/cleanup-sweep-old",
    )
    .await?;
    let (renewed, _renew_old_pipeline, _) = suggest_pending(
        &catalog,
        "RenewTool",
        "Acme",
        "https://example.org/jobs/cleanup-sweep-renew-old",
    )
    .await?;
    let old_orphan = create!(KnowledgeTopic {
        name: "OldOrphan",
        category_id: category_id("Other").await,
        status: TopicStatus::Pending,
    })
    .await?;

    let chapter_guarded = suggest_pending(
        &catalog,
        "ChapterTool",
        "Acme",
        "https://example.org/jobs/cleanup-sweep-chapter",
    )
    .await?
    .0;
    create!(KnowledgeChapter {
        topic_id: chapter_guarded.id,
        kind: ChapterKind::Lesson,
        objective: "Guard objective",
        objective_key: "guard objective",
        state: ChapterState::Failed,
        attempt: 1,
        started_at: None,
        content: None,
        model: None,
        generated_at: None,
        title: Some("Guard objective"),
        edited_at: None,
        archived_at: None,
    })
    .await?;

    let go_job = job_with_company(Some("Acme"), Some("Backend Engineer"), Some("Go"));
    let (old_go_pipeline, old_go_scan) = evaluated_job(&go_job, "https://example.org/jobs/cleanup-sweep-go").await?;
    knowledge_actions::replace(&catalog, &old_go_pipeline, &old_go_scan, &go_job, Some(&[]), true).await?;

    let go_evidence_job = job_with_company(Some("Acme"), Some("Backend Engineer"), Some("Go required."));
    let (go_evidence_pipeline, go_evidence_scan) =
        evaluated_job(&go_evidence_job, "https://example.org/jobs/cleanup-sweep-go-evidence").await?;
    knowledge_actions::replace(
        &catalog,
        &go_evidence_pipeline,
        &go_evidence_scan,
        &go_evidence_job,
        Some(&[]),
        true,
    )
    .await?;

    let excluded_go_job = job_with_company(Some("Globex"), Some("Backend Engineer"), Some("Go"));
    let (excluded_go_pipeline, excluded_go_scan) =
        evaluated_job(&excluded_go_job, "https://example.org/jobs/cleanup-sweep-go-excluded").await?;
    knowledge_actions::replace(
        &catalog,
        &excluded_go_pipeline,
        &excluded_go_scan,
        &excluded_go_job,
        Some(&[]),
        true,
    )
    .await?;
    let excluded_extraction = extraction_for(excluded_go_pipeline.id).await?.unwrap();
    knowledge_actions::resolve(
        go_id,
        excluded_go_pipeline.id,
        excluded_extraction.id,
        knowledge_actions::Decision::Excluded,
    )
    .await?;

    let archived = create!(KnowledgeTopic {
        name: "ArchivedCleanup",
        category_id: category_id("Other").await,
        status: TopicStatus::Accepted,
        archived_at: Some(laravel::now()),
    })
    .await?;
    let dismissed = create!(KnowledgeTopic {
        name: "DismissedCleanup",
        category_id: category_id("Other").await,
        status: TopicStatus::Dismissed,
    })
    .await?;
    create!(KnowledgeTopicAlias {
        key: key("dismissed cleanup"),
        topic_id: dismissed.id,
        spelling: "DismissedCleanup",
    })
    .await?;

    // A later scan renews `RenewTool` and a recent orphan is still young.
    app.travel(48.hours());
    suggest_pending(
        &catalog,
        "RenewTool",
        "Cedar",
        "https://example.org/jobs/cleanup-sweep-renew-new",
    )
    .await?;
    let recent_orphan = create!(KnowledgeTopic {
        name: "RecentOrphan",
        category_id: category_id("Other").await,
        status: TopicStatus::Pending,
    })
    .await?;
    assert_eq!(topic_link_count(renewed.id).await?, 2);

    // Reach exactly 72 hours past the original scans and sweep.
    app.travel(24.hours());
    let extraction_ids_before: Vec<i64> = db::table("knowledge_extractions")
        .select(["id"])
        .order_by(db::col("id").asc())
        .pluck(db::col("id"))
        .await?;
    let revision = archive_catalog_revision().await?;
    knowledge_actions::start_reindex(revision).await?;
    knowledge_cleanup::prune_expired().await?;

    // The expired subject and the old orphan are gone; the renewed subject keeps
    // only its recent link; the recent orphan and protected rows survive.
    assert!(KnowledgeTopic::find(old_tool.id).await?.is_none());
    assert!(KnowledgeTopic::find(old_orphan.id).await?.is_none());
    assert_eq!(topic_link_count(renewed.id).await?, 1);
    assert!(KnowledgeTopic::find(recent_orphan.id).await?.is_some());
    assert!(KnowledgeTopic::find(chapter_guarded.id).await?.is_some());
    assert!(KnowledgeTopic::find(archived.id).await?.is_some());
    assert!(KnowledgeTopic::find(dismissed.id).await?.is_some());
    assert!(link(&old_go_pipeline, go_id).await?.is_none(), "old Go review removed");
    assert!(
        link(&go_evidence_pipeline, go_id).await?.is_some(),
        "ordinary Go evidence survives"
    );
    assert_eq!(
        link(&excluded_go_pipeline, go_id)
            .await?
            .unwrap()
            .join
            .decision
            .as_deref(),
        Some("excluded"),
        "explicit exclusion survives"
    );

    // Removed identities dropped their aliases; extractions are untouched.
    assert!(
        KnowledgeTopicAlias::first_where(KnowledgeTopicAlias::key.eq(key("OldTool")))
            .await?
            .is_none()
    );
    let extraction_ids_after: Vec<i64> = db::table("knowledge_extractions")
        .select(["id"])
        .order_by(db::col("id").asc())
        .pluck(db::col("id"))
        .await?;
    assert_eq!(extraction_ids_after, extraction_ids_before);

    // One revision increment for the removed identities, an active reindex now
    // stale, and no further increment on a repeat sweep.
    assert_eq!(archive_catalog_revision().await?, revision + 1);
    let (_, after_id, through_id, run_revision, revision_after) = reindex_state().await?;
    assert!(
        through_id.is_some_and(|through| after_id < through),
        "reindex still active"
    );
    assert_eq!(run_revision, Some(revision));
    assert_eq!(revision_after, revision + 1);
    knowledge_cleanup::prune_expired().await?;
    assert_eq!(archive_catalog_revision().await?, revision + 1);

    // The sweep is a no-op when the Vault is disabled (non-SQLite).
    let disabled = disabled_knowledge_app();
    disabled
        .scope(async || knowledge_cleanup::prune_expired().await)
        .await?;

    http.assert_sent_count(0);
    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_cleanup_stale_reviews(app: Application) -> laravel::Result<()> {
    let http = client::fake();
    let catalog = Catalog::load().await?;
    let go_id = catalog.lookup("Go").unwrap().id;
    let admin = User::factory().admin().create().await?;

    app.freeze_second();

    // A pending subject and a Go match that will be just-expired, plus a
    // pending subject a later scan keeps alive.
    let (stale_tool, _stale_pipeline, _stale_scan) =
        suggest_pending(&catalog, "StaleTool", "Acme", "https://example.org/jobs/stale-tool").await?;
    let (mixed, mixed_old_pipeline, _mixed_old_scan) = suggest_pending(
        &catalog,
        "MixedTool",
        "Acme",
        "https://example.org/jobs/stale-mixed-old",
    )
    .await?;
    let go_job = job_with_company(Some("Acme"), Some("Backend Engineer"), Some("Go"));
    let (go_pipeline, go_scan) = evaluated_job(&go_job, "https://example.org/jobs/stale-go").await?;
    knowledge_actions::replace(&catalog, &go_pipeline, &go_scan, &go_job, Some(&[]), true).await?;
    let go_extraction = extraction_for(go_pipeline.id).await?.unwrap();

    // Renew the mixed subject with a later scan.
    app.travel(48.hours());
    let (_, mixed_recent_pipeline, _) = suggest_pending(
        &catalog,
        "MixedTool",
        "Cedar",
        "https://example.org/jobs/stale-mixed-new",
    )
    .await?;
    assert_eq!(topic_link_count(mixed.id).await?, 2);

    // Just at expiry: the original scans are over their 72 hours.
    app.travel(24.hours());

    // Accept and dismiss reject an expired pending subject.
    for action in ["accept", "dismiss"] {
        app.patch(format!("/admin/knowledge-vault/suggestions/{}", stale_tool.id))
            .acting_as(&admin)
            .json(json!({"action": action}))
            .await
            .assert_status(422)
            .assert_invalid(&["action"]);
    }
    app.patch(format!("/admin/knowledge-vault/suggestions/{}", stale_tool.id))
        .acting_as(&admin)
        .json(json!({"action": "merge", "target_id": go_id}))
        .await
        .assert_status(422)
        .assert_invalid(&["action"]);

    // A stale match resolution rejects on the extraction identifier.
    app.patch(format!(
        "/admin/knowledge-vault/topics/{go_id}/matches/{}",
        go_pipeline.id
    ))
    .acting_as(&admin)
    .json(json!({"extraction_id": go_extraction.id, "decision": "required"}))
    .await
    .assert_status(422)
    .assert_invalid(&["extraction_id"]);

    // A still-live subject with an older excerpt accepts, carrying only the
    // recent evidence across.
    knowledge_actions::review(mixed.id, knowledge_actions::Review::Accept(None)).await?;
    assert_eq!(
        KnowledgeTopic::find_or_fail(mixed.id).await?.status,
        TopicStatus::Accepted
    );
    assert_eq!(topic_link_count(mixed.id).await?, 1);
    assert!(link(&mixed_old_pipeline, mixed.id).await?.is_none());
    assert!(link(&mixed_recent_pipeline, mixed.id).await?.is_some());

    // Two connections over one SQLite file: a committed review survives the
    // sweep, and a later stale action cannot recreate a deleted record.
    let database = FileDatabase::new();
    let first_app = database.app();
    let second_app = database.app();

    let (file_admin, keep_id, gone_id) = first_app
        .scope(async || {
            let admin = User::factory().admin().create().await?;
            if Cv::query().first().await?.is_none() {
                create!(Cv {
                    cv_type: app::models::CvType::Custom,
                    profile_name: "Cleanup test profile",
                    base_cv_id: None::<u64>,
                    full_name: "Alex Example",
                    role: "Engineer",
                    location: String::new(),
                    linkedin_url: String::new(),
                    github_url: String::new(),
                    summary: "Cleanup fixture summary",
                    work_history: db::Json(vec![]),
                    skills: db::Json(vec![]),
                    projects: db::Json(vec![]),
                    education: db::Json(vec![]),
                    certificates: db::Json(vec![]),
                    status: Cv::ACTIVE,
                    pipeline_id: None::<i64>,
                })
                .await?;
            }
            let catalog = Catalog::load().await?;
            let (keep, _keep_pipeline, _keep_scan) =
                suggest_pending(&catalog, "KeepAcross", "Acme", "https://example.org/jobs/stale-keep").await?;
            let (gone, _gone_pipeline, gone_scan) =
                suggest_pending(&catalog, "GoneAcross", "Acme", "https://example.org/jobs/stale-gone").await?;
            let old = laravel::now().timestamp().as_second() - 73 * 3600;
            db::query!("UPDATE scans SET created_at = {old} WHERE id = {gone_scan.id}")
                .update()
                .await?;
            Ok::<_, laravel::Error>((admin, keep.id, gone.id))
        })
        .await?;

    first_app
        .scope(async || knowledge_actions::review(keep_id, knowledge_actions::Review::Accept(None)).await)
        .await?;
    second_app
        .scope(async || knowledge_cleanup::prune_expired().await)
        .await?;

    let keep_survived: bool = first_app
        .scope(async || -> laravel::Result<bool> {
            Ok(KnowledgeTopic::find_or_fail(keep_id).await?.status == TopicStatus::Accepted)
        })
        .await?;
    assert!(keep_survived);
    let gone_removed: bool = first_app
        .scope(async || -> laravel::Result<bool> { Ok(KnowledgeTopic::find(gone_id).await?.is_none()) })
        .await?;
    assert!(gone_removed);

    first_app
        .patch(format!("/admin/knowledge-vault/suggestions/{gone_id}"))
        .acting_as(&file_admin)
        .json(json!({"action": "accept"}))
        .await
        .assert_status(422)
        .assert_invalid(&["action"]);
    let gone_still_removed: bool = first_app
        .scope(async || -> laravel::Result<bool> { Ok(KnowledgeTopic::find(gone_id).await?.is_none()) })
        .await?;
    assert!(gone_still_removed);

    // A forced delete failure rolls the whole sweep back.
    let catalog = Catalog::load().await?;
    let (_fail_tool, _fail_pipeline, fail_scan) =
        suggest_pending(&catalog, "FailTool", "Acme", "https://example.org/jobs/stale-fail").await?;
    let old = laravel::now().timestamp().as_second() - 73 * 3600;
    db::query!("UPDATE scans SET created_at = {old} WHERE id = {fail_scan.id}")
        .update()
        .await?;
    let before = (
        archive_catalog_revision().await?,
        KnowledgeTopic::query().count().await?,
        db::table("knowledge_topic_pipeline").count().await?,
        db::table("knowledge_topic_aliases").count().await?,
    );
    db::query!(
        "CREATE TRIGGER fail_cleanup_delete BEFORE DELETE ON knowledge_topics \
         BEGIN SELECT RAISE(ABORT, 'delete failed'); END"
    )
    .statement()
    .await?;
    assert!(knowledge_cleanup::prune_expired().await.is_err());
    db::query!("DROP TRIGGER fail_cleanup_delete").statement().await?;
    let after = (
        archive_catalog_revision().await?,
        KnowledgeTopic::query().count().await?,
        db::table("knowledge_topic_pipeline").count().await?,
        db::table("knowledge_topic_aliases").count().await?,
    );
    assert_eq!(after, before);

    http.assert_sent_count(0);
    Ok(())
}

#[cfg(not(feature = "standalone"))]
async fn clear_state() -> laravel::Result<(usize, usize, usize)> {
    let pending = pending_topic_count().await?;
    let disputes = db::table("knowledge_topic_pipeline")
        .filter(db::col("intent").eq("review"))
        .filter(db::col("decision").is_null())
        .count()
        .await? as usize;
    let references = db::table("knowledge_cleared_scans").count().await? as usize;
    Ok((pending, disputes, references))
}

#[cfg(not(feature = "standalone"))]
async fn suggestions_snapshot(app: &Application, admin: &User) -> laravel::Result<String> {
    let page = app
        .get("/admin/knowledge-vault/suggestions")
        .acting_as(admin)
        .await
        .assert_ok()
        .assert_inertia();
    Ok(page.page().props["cleanup_snapshot"]
        .as_str()
        .expect("cleanup_snapshot prop")
        .to_string())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_cleanup_clear_all(app: Application) -> laravel::Result<()> {
    let http = client::fake();
    let catalog = Catalog::load().await?;
    let admin = User::factory().admin().create().await?;
    let go_id = catalog.lookup("Go").unwrap().id;

    app.freeze_second();

    // Accepted Go evidence that a clear must leave untouched.
    let evidence_job = job_with_company(Some("Acme"), Some("Backend Engineer"), Some("Go required."));
    let (evidence_pipeline, _) =
        indexed_job(&catalog, &evidence_job, "https://example.org/jobs/clear-all-evidence").await?;

    // 26 pending subjects and 26 ambiguous Go matches, like the pagination fixture.
    for index in 0..26 {
        let description = format!("Tool {index:02} required.");
        let job = job_with_company(Some("Acme"), Some("Platform Engineer"), Some(&description));
        let observations = [Observation {
            term: format!("Tool {index:02}"),
            category: "Other".into(),
            intent: Intent::Required,
            evidence: description.clone(),
        }];
        let url = format!("https://example.org/jobs/clear-all-pending-{index}");
        let (pipeline, scan) = evaluated_job(&job, &url).await?;
        knowledge_actions::replace(&catalog, &pipeline, &scan, &job, Some(&observations), true).await?;
    }
    for index in 0..26 {
        let job = job_with_company(Some("Acme"), Some("Backend Engineer"), Some("Go"));
        let url = format!("https://example.org/jobs/clear-all-dispute-{index}");
        indexed_job(&catalog, &job, &url).await?;
    }

    // Confirm from page two with a merge search; totals are search-independent.
    let page = app
        .get("/admin/knowledge-vault/suggestions?page=2&dispute_page=2&q=go")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    page.equals("pagination.total", 26)
        .equals("dispute_pagination.total", 26);
    let snapshot = suggestions_snapshot(&app, &admin).await?;

    app.delete("/admin/knowledge-vault/suggestions")
        .acting_as(&admin)
        .json(json!({"confirmed": true, "snapshot": snapshot}))
        .await
        .assert_redirect()
        .assert_session_has("status", "Suggestions cleared.");

    let after = app
        .get("/admin/knowledge-vault/suggestions")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    after.equals("pending_count", 0);
    assert_eq!(db::table("knowledge_cleared_scans").count().await? as usize, 52);
    assert!(
        link(&evidence_pipeline, go_id).await?.is_some(),
        "accepted Go evidence survives"
    );

    // A scan contributing to both sections holds one reference.
    let shared_job = job_with_company(
        Some("Initech"),
        Some("Platform Engineer"),
        Some("Go and OpenTofu are used."),
    );
    let shared_observation = [Observation {
        term: "OpenTofu".into(),
        category: "Infrastructure".into(),
        intent: Intent::Preferred,
        evidence: "OpenTofu are used".into(),
    }];
    let (shared_pipeline, shared_scan) =
        evaluated_job(&shared_job, "https://example.org/jobs/clear-all-shared").await?;
    knowledge_actions::replace(
        &catalog,
        &shared_pipeline,
        &shared_scan,
        &shared_job,
        Some(&shared_observation),
        true,
    )
    .await?;
    let page = app
        .get("/admin/knowledge-vault/suggestions")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    page.equals("pending_count", 2);
    let snapshot = suggestions_snapshot(&app, &admin).await?;
    app.delete("/admin/knowledge-vault/suggestions")
        .acting_as(&admin)
        .json(json!({"confirmed": true, "snapshot": snapshot}))
        .await
        .assert_redirect();
    let shared_references: i64 =
        db::query!("SELECT COUNT(*) FROM knowledge_cleared_scans WHERE scan_id = {shared_scan.id}")
            .scalar()
            .await?
            .unwrap_or_default();
    assert_eq!(shared_references, 1);

    // Reindex and rescore before 72 hours must not revive cleared subjects.
    let revision = archive_catalog_revision().await?;
    knowledge_actions::start_reindex(revision).await?;
    let (run_id, _, _, _, _) = reindex_state().await?;
    finish_reindex_run(run_id).await?;
    for pipeline_id in [shared_pipeline.id] {
        db::table("scans")
            .filter(db::col("pipeline_id").eq(pipeline_id))
            .update(laravel::db::values! { evaluated_at: laravel::now().plus(1.hours()).timestamp() })
            .await?;
    }
    knowledge_actions::start_reindex(revision).await?;
    let (run_id, _, _, _, _) = reindex_state().await?;
    finish_reindex_run(run_id).await?;
    assert_eq!(pending_topic_count().await?, 0);

    // A genuinely new scan can rediscover the same spelling immediately.
    let rediscovery_job = job_with_company(
        Some("Cedar"),
        Some("Platform Engineer"),
        Some("Experience with OpenTofu is a plus."),
    );
    let rediscovery_observation = [Observation {
        term: "OpenTofu".into(),
        category: "Infrastructure".into(),
        intent: Intent::Preferred,
        evidence: "Experience with OpenTofu is a plus.".into(),
    }];
    let (rediscovery_pipeline, rediscovery_scan) =
        evaluated_job(&rediscovery_job, "https://example.org/jobs/clear-all-rediscovery").await?;
    knowledge_actions::replace(
        &catalog,
        &rediscovery_pipeline,
        &rediscovery_scan,
        &rediscovery_job,
        Some(&rediscovery_observation),
        true,
    )
    .await?;
    assert!(pending_topic_count().await? > 0);

    // After 72 hours the sweep removes every reference without revival.
    app.travel(259_201.seconds());
    knowledge_cleanup::prune_expired().await?;
    assert_eq!(db::table("knowledge_cleared_scans").count().await? as usize, 0);
    assert_eq!(pending_topic_count().await?, 0);

    http.assert_sent_count(0);
    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_cleanup_changed_snapshot(app: Application) -> laravel::Result<()> {
    let catalog = Catalog::load().await?;
    let admin = User::factory().admin().create().await?;
    let go_id = catalog.lookup("Go").unwrap().id;

    app.freeze_second();

    // 1. Exchange one subject for another with equal totals.
    let (swap_a, _, _) = suggest_pending(&catalog, "SwapA", "Acme", "https://example.org/jobs/changed-swap-a").await?;
    let (_swap_b, _, _) = suggest_pending(&catalog, "SwapB", "Acme", "https://example.org/jobs/changed-swap-b").await?;
    let snapshot = suggestions_snapshot(&app, &admin).await?;
    swap_a.delete().await?;
    suggest_pending(&catalog, "SwapC", "Acme", "https://example.org/jobs/changed-swap-c").await?;
    let before = clear_state().await?;
    app.delete("/admin/knowledge-vault/suggestions")
        .acting_as(&admin)
        .json(json!({"confirmed": true, "snapshot": snapshot}))
        .await
        .assert_status(422)
        .assert_invalid(&["snapshot"]);
    assert_eq!(clear_state().await?, before);

    // 2. Renew a subject: a second scan changes the token.
    let (_renewed, _, _) = suggest_pending(
        &catalog,
        "RenewTool",
        "Acme",
        "https://example.org/jobs/changed-renew-old",
    )
    .await?;
    let snapshot = suggestions_snapshot(&app, &admin).await?;
    suggest_pending(
        &catalog,
        "RenewTool",
        "Cedar",
        "https://example.org/jobs/changed-renew-new",
    )
    .await?;
    let before = clear_state().await?;
    app.delete("/admin/knowledge-vault/suggestions")
        .acting_as(&admin)
        .json(json!({"confirmed": true, "snapshot": snapshot}))
        .await
        .assert_status(422)
        .assert_invalid(&["snapshot"]);
    assert_eq!(clear_state().await?, before);

    // 3. Review from a second tab resolves the match.
    let go_job = job_with_company(Some("Acme"), Some("Backend Engineer"), Some("Go"));
    let (go_pipeline, go_scan) = evaluated_job(&go_job, "https://example.org/jobs/changed-go").await?;
    knowledge_actions::replace(&catalog, &go_pipeline, &go_scan, &go_job, Some(&[]), true).await?;
    let go_extraction = extraction_for(go_pipeline.id).await?.unwrap();
    let snapshot = suggestions_snapshot(&app, &admin).await?;
    knowledge_actions::resolve(
        go_id,
        go_pipeline.id,
        go_extraction.id,
        knowledge_actions::Decision::Preferred,
    )
    .await?;
    let before = clear_state().await?;
    app.delete("/admin/knowledge-vault/suggestions")
        .acting_as(&admin)
        .json(json!({"confirmed": true, "snapshot": snapshot}))
        .await
        .assert_status(422)
        .assert_invalid(&["snapshot"]);
    assert_eq!(clear_state().await?, before);

    // 4. Expire a match: the clock moves past its deadline.
    let expire_go_job = job_with_company(Some("Globex"), Some("Backend Engineer"), Some("Go"));
    let (expire_pipeline, expire_scan) =
        evaluated_job(&expire_go_job, "https://example.org/jobs/changed-go-expire").await?;
    knowledge_actions::replace(
        &catalog,
        &expire_pipeline,
        &expire_scan,
        &expire_go_job,
        Some(&[]),
        true,
    )
    .await?;
    let snapshot = suggestions_snapshot(&app, &admin).await?;
    app.travel(259_201.seconds());
    let before = clear_state().await?;
    app.delete("/admin/knowledge-vault/suggestions")
        .acting_as(&admin)
        .json(json!({"confirmed": true, "snapshot": snapshot}))
        .await
        .assert_status(422)
        .assert_invalid(&["snapshot"]);
    assert_eq!(clear_state().await?, before);

    // 5. Force a delete failure after reference insertion: everything rolls back.
    let (_rollback, _, _) = suggest_pending(
        &catalog,
        "RollbackTool",
        "Acme",
        "https://example.org/jobs/changed-rollback",
    )
    .await?;
    let snapshot = suggestions_snapshot(&app, &admin).await?;
    let before = clear_state().await?;
    db::query!(
        "CREATE TRIGGER fail_clear_delete BEFORE DELETE ON knowledge_topics \
         BEGIN SELECT RAISE(ABORT, 'delete failed'); END"
    )
    .statement()
    .await?;
    assert!(knowledge_cleanup::clear_all(&snapshot).await.is_err());
    db::query!("DROP TRIGGER fail_clear_delete").statement().await?;
    assert_eq!(clear_state().await?, before);

    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_clear_all_access(app: Application) -> laravel::Result<()> {
    let http = client::fake();
    let catalog = Catalog::load().await?;
    let admin = User::factory().admin().create().await?;
    let member = User::factory().create().await?;

    let (clear_tool, _, _) = suggest_pending(
        &catalog,
        "ClearAccessTool",
        "Acme",
        "https://example.org/jobs/access-clear",
    )
    .await?;
    let clear_go_job = job_with_company(Some("Acme"), Some("Backend Engineer"), Some("Go"));
    let (clear_go_pipeline, clear_go_scan) =
        evaluated_job(&clear_go_job, "https://example.org/jobs/access-clear-go").await?;
    knowledge_actions::replace(
        &catalog,
        &clear_go_pipeline,
        &clear_go_scan,
        &clear_go_job,
        Some(&[]),
        true,
    )
    .await?;
    let clear_snapshot = suggestions_snapshot(&app, &admin).await?;
    let clear_url = "/admin/knowledge-vault/suggestions";

    app.delete(clear_url)
        .form([("confirmed", "true"), ("snapshot", clear_snapshot.as_str())])
        .await
        .assert_redirect_to("/admin/login");
    app.delete(clear_url)
        .acting_as(&member)
        .json(json!({"confirmed": true, "snapshot": clear_snapshot}))
        .await
        .assert_status(404);
    disabled_knowledge_app()
        .delete(clear_url)
        .acting_as(&admin)
        .json(json!({"confirmed": true, "snapshot": clear_snapshot}))
        .await
        .assert_status(404);

    app.delete(clear_url)
        .acting_as(&admin)
        .json(json!({"snapshot": clear_snapshot}))
        .await
        .assert_status(422)
        .assert_invalid(&["confirmed"]);
    app.delete(clear_url)
        .acting_as(&admin)
        .json(json!({"confirmed": false, "snapshot": clear_snapshot}))
        .await
        .assert_status(422)
        .assert_invalid(&["confirmed"]);
    app.delete(clear_url)
        .acting_as(&admin)
        .json(json!({"confirmed": true, "snapshot": "not-hex"}))
        .await
        .assert_status(422)
        .assert_invalid(&["snapshot"]);
    app.delete(clear_url)
        .acting_as(&admin)
        .json(json!({"confirmed": true, "snapshot": clear_snapshot, "unexpected": true}))
        .await
        .assert_status(422)
        .assert_invalid(&["unexpected"]);

    app.delete(clear_url)
        .acting_as(&admin)
        .json(json!({"confirmed": true, "snapshot": clear_snapshot}))
        .await
        .assert_redirect()
        .assert_session_has("status", "Suggestions cleared.");
    assert!(KnowledgeTopic::find(clear_tool.id).await?.is_none());

    app.delete(clear_url)
        .acting_as(&admin)
        .json(json!({"confirmed": true, "snapshot": clear_snapshot}))
        .await
        .assert_status(422)
        .assert_invalid(&["snapshot"]);

    http.assert_sent_count(0);
    Ok(())
}

struct ChapterDatabase {
    _dir: tempfile::TempDir,
    url: String,
}

impl ChapterDatabase {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("knowledge-chapters.sqlite");
        let url = format!(
            "sqlite://{}?mode=rwc&journal_mode=wal&busy_timeout=5000&foreign_keys=on",
            path.display()
        );
        Self { _dir: dir, url }
    }

    fn app(&self, ai_base_url: Option<&str>) -> Application {
        let mut builder = app::configure().for_testing(env!("CARGO_MANIFEST_DIR")).with_envs([
            ("DATABASE_URL", self.url.as_str()),
            ("CV_SEED_DIR", ""),
            ("CV_TYPE", "full_stack_developer"),
            ("QUEUE_CONNECTION", "sync"),
            ("SESSION_DRIVER", "memory"),
            ("CACHE_STORE", "memory"),
            ("APP_URL", "http://127.0.0.1:49737"),
        ]);
        builder = match ai_base_url {
            Some(base) => builder
                .with_env("AI_PROVIDER", "custom")
                .with_env("AI_API_KEY", "synthetic-key")
                .with_env("AI_MODEL", "knowledge-test")
                .with_env("AI_BASE_URL", format!("{base}/v1"))
                .with_env("AI_REASONING_EFFORT", "")
                .with_env("AI_SESSION_ID", ""),
            None => builder
                .with_env("AI_PROVIDER", "custom")
                .with_env("AI_API_KEY", "")
                .with_env("AI_MODEL", "test-model")
                .with_env("AI_BASE_URL", "")
                .with_env("AI_REASONING_EFFORT", "")
                .with_env("AI_SESSION_ID", ""),
        };
        builder.create()
    }
}

async fn chapter_setup(ai_base_url: &str) -> laravel::Result<(ChapterDatabase, Application)> {
    let database = ChapterDatabase::new();
    let app = database.app(Some(ai_base_url));
    let _ = app.scope(laravel::db::migrate).await?;
    app.scope(async || -> laravel::Result<()> {
        if Cv::query().first().await?.is_none() {
            create!(Cv {
                cv_type: app::models::CvType::Custom,
                profile_name: "Chapter test profile",
                base_cv_id: None::<u64>,
                full_name: "Alex Example",
                role: "Engineer",
                location: String::new(),
                linkedin_url: String::new(),
                github_url: String::new(),
                summary: "Chapter fixture summary",
                work_history: db::Json(vec![]),
                skills: db::Json(vec![]),
                projects: db::Json(vec![]),
                education: db::Json(vec![]),
                certificates: db::Json(vec![]),
                status: Cv::ACTIVE,
                pipeline_id: None::<i64>,
            })
            .await?;
        }
        Ok(())
    })
    .await?;
    Ok((database, app))
}

#[laravel::test(app = sqlite)]
async fn knowledge_replay_description_backfill(_app: Application) -> laravel::Result<()> {
    use app::models::ScanSource;
    use app::services::job_scan::sources::{SourceFetch, SourceFetcher, execute_fetch_source};
    struct Replay;
    impl SourceFetcher for Replay {
        async fn fetch_source(
            &self,
            url: &url::Url,
            _: bool,
        ) -> Result<SourceFetch, app::services::job_scan::fetch::FetchError> {
            Ok(SourceFetch {
                final_url: url.clone(),
                content_type: "text/html".into(),
                body: "<article><a href='https://example.org/jobs/replay'>Dev</a><p>Rust required.</p></article>"
                    .into(),
                used_browser: false,
            })
        }
    }
    let (_database, app) = chapter_setup("http://127.0.0.1:1").await?;
    app.scope(async || -> laravel::Result<()> {
        let mut source = ScanSource::factory().create().await?;
        let mapping = serde_json::from_value(json!({
            "kind":"html","list":"article","version":3,
            "fields":{"url":{"select":"a","attr":"href"},"description":{"select":"p"}}
        }))?;
        update!(source {
            mapping: Some(db::Json(mapping)),
            favicon_attempted_at: Some(laravel::now())
        })
        .await?;
        let job = knowledge_job(Some("Dev"), None);
        let (pipeline, scan) = evaluated_job(&job, "https://example.org/jobs/replay").await?;
        knowledge_actions::replace(&Catalog::load().await?, &pipeline, &scan, &job, Some(&[]), true).await?;
        let query = serde_json::from_value(json!({}))?;
        assert_eq!(app::support::knowledge::index(&query).await?.remaining, 0);
        execute_fetch_source(&source, &Replay, false).await?;
        let after = Pipeline::find_or_fail(pipeline.id).await?;
        assert_eq!(after.payload.unwrap()["description"], "Rust required.");
        assert!(extraction_for(pipeline.id).await?.is_none());
        assert_eq!(app::support::knowledge::index(&query).await?.remaining, 1);
        Ok(())
    })
    .await?;
    #[cfg(feature = "standalone")]
    {
        let conn = rusqlite::Connection::open(_database._dir.path().join("knowledge-chapters.sqlite")).unwrap();
        assert!(
            app::standalone::knowledge::export(&conn)
                .unwrap()
                .extractions
                .is_empty()
        );
    }
    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_chapter_title_lookup_error_releases_claim(_app: Application) -> laravel::Result<()> {
    let (_database, app) = chapter_setup("http://127.0.0.1:1").await?;
    app.scope(async || -> laravel::Result<()> {
        let id = Catalog::load().await?.lookup("Rust").unwrap().id;
        // Invalid UTF-8 makes the ready title query fail after claiming a different lesson.
        db::query!(
            "INSERT INTO knowledge_chapters \
             (topic_id, kind, objective, objective_key, state, attempt, content, created_at, updated_at) \
             VALUES ({id}, 'lesson', 'Prior', 'prior', 'ready', 1, X'FF', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)"
        )
        .insert()
        .await?;
        assert!(
            app::actions::knowledge_chapters::request(id, Some("Next"))
                .await
                .is_err()
        );
        let state: String = db::query!("SELECT state FROM knowledge_chapters WHERE objective_key = 'next'")
            .scalar()
            .await?
            .unwrap();
        assert_eq!(state, "failed");
        Ok(())
    })
    .await
}

#[cfg(not(feature = "standalone"))]
fn chapter_chat_body(content: &str) -> String {
    json!({
        "id": "chatcmpl-chapter",
        "object": "chat.completion",
        "created": 0,
        "model": "knowledge-test",
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": content },
            "finish_reason": "stop"
        }],
        "usage": { "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 }
    })
    .to_string()
}

#[cfg(not(feature = "standalone"))]
fn chapter_lesson_json(solution: &str) -> String {
    json!({
        "explanation": "A lesson explanation.",
        "examples": [{ "explanation": "A worked example.", "code": "SELECT 1;" }],
        "exercise": "Try the query.",
        "solution": solution
    })
    .to_string()
}

#[cfg(not(feature = "standalone"))]
fn chapter_outline_json(objectives: &[&str]) -> String {
    json!({ "objectives": objectives }).to_string()
}

#[cfg(not(feature = "standalone"))]
fn chapter_prompt_data(body: &serde_json::Value) -> serde_json::Value {
    body["messages"]
        .as_array()
        .and_then(|messages| messages.last())
        .and_then(|message| message["content"].as_str())
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or(serde_json::Value::Null)
}

#[cfg(not(feature = "standalone"))]
fn chapter_is_outline(body: &serde_json::Value) -> bool {
    body["messages"][0]["content"]
        .as_str()
        .is_some_and(|system| system.contains("learning outline"))
}

#[cfg(not(feature = "standalone"))]
fn counted_chapter_server<F>(handler: F) -> (String, std::sync::mpsc::Receiver<CapturedRequest>, Arc<AtomicUsize>)
where
    F: Fn(usize, &serde_json::Value) -> (u16, &'static str, String) + Send + 'static,
{
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let (base, requests) = serve_dynamic(move |body| {
        let call = counter.fetch_add(1, Ordering::SeqCst);
        handler(call, body)
    });
    (base, requests, calls)
}

#[derive(db::FromRow, Debug, Clone, PartialEq, Eq)]
#[cfg(not(feature = "standalone"))]
struct ChapterRow {
    id: i64,
    kind: String,
    objective: String,
    objective_key: String,
    state: String,
    attempt: i64,
    started_at: Option<laravel::time::Timestamp>,
    content: Option<String>,
    model: Option<String>,
    generated_at: Option<laravel::time::Timestamp>,
    title: Option<String>,
    authorship: String,
    edited_at: Option<laravel::time::Timestamp>,
    archived_at: Option<laravel::time::Timestamp>,
    revision: i64,
    created_at: laravel::time::Timestamp,
    updated_at: laravel::time::Timestamp,
}

#[cfg(not(feature = "standalone"))]
async fn chapter_rows(app: &Application, topic_id: i64) -> laravel::Result<Vec<ChapterRow>> {
    app.scope(async || {
        db::table("knowledge_chapters")
            .select([
                "id",
                "kind",
                "objective",
                "objective_key",
                "state",
                "attempt",
                "started_at",
                "content",
                "model",
                "generated_at",
                "title",
                "authorship",
                "edited_at",
                "archived_at",
                "revision",
                "created_at",
                "updated_at",
            ])
            .filter(db::col("topic_id").eq(topic_id))
            .order_by(db::col("id").asc())
            .get::<ChapterRow>()
            .await
    })
    .await
}

#[cfg(not(feature = "standalone"))]
async fn chapter_row(app: &Application, topic_id: i64, objective_key: &str) -> laravel::Result<ChapterRow> {
    app.scope(async || {
        db::table("knowledge_chapters")
            .select([
                "id",
                "kind",
                "objective",
                "objective_key",
                "state",
                "attempt",
                "started_at",
                "content",
                "model",
                "generated_at",
                "title",
                "authorship",
                "edited_at",
                "archived_at",
                "revision",
                "created_at",
                "updated_at",
            ])
            .filter(db::col("topic_id").eq(topic_id))
            .filter(db::col("kind").eq("lesson"))
            .filter(db::col("objective_key").eq(objective_key))
            .first::<ChapterRow>()
            .await
            .map(|row| row.expect("chapter row"))
    })
    .await
}

#[cfg(not(feature = "standalone"))]
async fn objective_rows(app: &Application, topic_id: i64, objective_key: &str) -> laravel::Result<u64> {
    app.scope(async || {
        db::table("knowledge_chapters")
            .filter(db::col("topic_id").eq(topic_id))
            .filter(db::col("kind").eq("lesson"))
            .filter(db::col("objective_key").eq(objective_key))
            .count()
            .await
    })
    .await
}

#[cfg(not(feature = "standalone"))]
fn stored_lesson(row: &ChapterRow) -> app::services::knowledge::handbook::Lesson {
    match serde_json::from_str::<Content>(row.content.as_deref().expect("lesson content")) {
        Ok(Content::Lesson(lesson)) => lesson,
        other => panic!("stored chapter is not a lesson: {other:?}"),
    }
}

#[cfg(not(feature = "standalone"))]
fn lesson_example(explanation: &str, code: Option<&str>) -> serde_json::Value {
    let mut example = serde_json::Map::new();
    example.insert("explanation".into(), json!(explanation));
    if let Some(code) = code {
        example.insert("code".into(), json!(code));
    }
    serde_json::Value::Object(example)
}

#[cfg(not(feature = "standalone"))]
fn lesson_content_json(
    explanation: &str,
    examples: Vec<serde_json::Value>,
    exercise: &str,
    solution: &str,
) -> serde_json::Value {
    json!({
        "explanation": explanation,
        "examples": examples,
        "exercise": exercise,
        "solution": solution
    })
}

#[cfg(not(feature = "standalone"))]
fn lesson_body(
    topic_id: i64,
    title: &str,
    objective: Option<&str>,
    revision: Option<i64>,
    vault_lesson: serde_json::Value,
) -> serde_json::Value {
    let mut body = json!({
        "topic_id": topic_id,
        "title": title,
        "vault_lesson": vault_lesson,
    });
    if let Some(objective) = objective {
        body["objective"] = json!(objective);
    }
    if let Some(revision) = revision {
        body["revision"] = json!(revision);
    }
    body
}

#[cfg(not(feature = "standalone"))]
fn lesson_form(
    topic_id: i64,
    title: &str,
    objective: Option<&str>,
    revision: Option<i64>,
    solution: &str,
) -> std::collections::HashMap<String, String> {
    let mut form = std::collections::HashMap::new();
    form.insert("topic_id".to_string(), topic_id.to_string());
    form.insert("title".to_string(), title.to_string());
    if let Some(objective) = objective {
        form.insert("objective".to_string(), objective.to_string());
    }
    if let Some(revision) = revision {
        form.insert("revision".to_string(), revision.to_string());
    }
    form.insert("vault_lesson[explanation]".to_string(), "Explain.".to_string());
    form.insert(
        "vault_lesson[examples][0][explanation]".to_string(),
        "Example.".to_string(),
    );
    form.insert("vault_lesson[examples][0][code]".to_string(), "let x = 1;".to_string());
    form.insert("vault_lesson[exercise]".to_string(), "Try it.".to_string());
    form.insert("vault_lesson[solution]".to_string(), solution.to_string());
    form
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_chapter_idempotent(_app: Application) -> laravel::Result<()> {
    let (arrived_tx, arrived_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let arrived_tx = std::sync::Mutex::new(Some(arrived_tx));
    let release_rx = std::sync::Mutex::new(Some(release_rx));

    let (base, requests, calls) = counted_chapter_server(move |call, body| {
        if chapter_is_outline(body) {
            return (
                200,
                "application/json",
                chapter_chat_body(&chapter_outline_json(&["Write a JOIN", "Index tuning", "Transactions"])),
            );
        }
        if call == 0 {
            arrived_tx.lock().unwrap().take().unwrap().send(()).unwrap();
            release_rx
                .lock()
                .unwrap()
                .take()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .unwrap();
        }
        let data = chapter_prompt_data(body);
        let objective = data["objective"].as_str().unwrap_or_default();
        let solution = if objective.contains("Index") {
            "SECOND_LESSON_BODY_CANARY"
        } else if objective.contains("Isolation") {
            "FOLLOW_UP_BODY_CANARY"
        } else {
            "EARLIER_LESSON_BODY_CANARY"
        };
        (
            200,
            "application/json",
            chapter_chat_body(&chapter_lesson_json(solution)),
        )
    });

    let (database, app) = chapter_setup(&base).await?;
    let second_app = database.app(Some(&base));

    let (admin, topic_id, rust_id, python_id, links_before) = app
        .scope(async || -> laravel::Result<(User, i64, i64, i64, u64)> {
            let admin = User::factory().admin().create().await?;
            let catalog = Catalog::load().await?;
            let postgres = catalog.lookup("PostgreSQL").unwrap();
            let rust = catalog.lookup("Rust").unwrap();
            let python = catalog.lookup("Python").unwrap();
            let parent_ids: Vec<i64> = db::table("knowledge_topic_relations")
                .select(["parent_id"])
                .filter(db::col("child_id").eq(postgres.id))
                .pluck(db::col("parent_id"))
                .await?;
            assert!(parent_ids.contains(&rust.id));
            assert!(parent_ids.contains(&python.id));

            let job = knowledge_job(Some("Data Engineer"), Some("PostgreSQL required."));
            let (pipeline, scan) = evaluated_job(&job, "https://example.org/jobs/chapter-idempotent").await?;
            knowledge_actions::replace(&catalog, &pipeline, &scan, &job, Some(&[]), true).await?;
            let links = db::table("knowledge_topic_pipeline").count().await?;
            assert!(links >= 1);
            Ok((admin, postgres.id, rust.id, python.id, links))
        })
        .await?;
    assert!(rust_id > 0 && python_id > 0);

    let url = format!("/admin/knowledge-vault/topics/{topic_id}/chapters");
    let first_request = second_app
        .post(&url)
        .acting_as(&admin)
        .json(json!({ "kind": "lesson", "objective": "  Write a JOIN " }));
    let first_task = tokio::spawn(async move { first_request.await });

    tokio::task::spawn_blocking(move || arrived_rx.recv_timeout(Duration::from_secs(10)))
        .await
        .unwrap()
        .expect("first provider request reached the server");

    let busy = app
        .post(&url)
        .acting_as(&admin)
        .json(json!({ "kind": "lesson", "objective": "write a join" }))
        .await;
    assert_eq!(busy.status().as_u16(), 409);
    assert!(!busy.json()["message"].as_str().unwrap_or_default().is_empty());
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "live claim must not call the provider twice"
    );

    release_tx.send(()).unwrap();
    let first_response = first_task.await.unwrap();
    assert_eq!(first_response.status().as_u16(), 200, "{}", first_response.text());
    let first_body = first_response.json();
    let first_id = first_body["id"].as_i64().expect("chapter id");
    assert_eq!(first_body.as_object().unwrap().len(), 1);

    let calls_after_first = calls.load(Ordering::SeqCst);
    let saved: u64 = app
        .scope(async || {
            db::table("knowledge_chapters")
                .filter(db::col("topic_id").eq(topic_id))
                .filter(db::col("kind").eq("lesson"))
                .filter(db::col("objective_key").eq(key("write a join")))
                .count()
                .await
        })
        .await?;
    assert_eq!((calls_after_first, saved), (1, 1));

    let reopened = app
        .get(format!("/admin/knowledge-vault/topics/{topic_id}?chapter={first_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    reopened
        .equals("chapter.id", first_id)
        .equals("chapter.kind", "lesson")
        .equals("chapter.objective", "Write a JOIN")
        .equals("chapter.content.solution", "EARLIER_LESSON_BODY_CANARY")
        .equals("chapter.model", "knowledge-test");
    assert!(reopened.page().props["chapter"]["generated_at"].is_string());
    let reopened_id = reopened.page().props["chapter"]["id"].as_i64().unwrap();
    assert_eq!(reopened_id, first_id);
    assert_eq!(calls.load(Ordering::SeqCst), 1, "reopening must not call the provider");

    let outline_response = app
        .post(&url)
        .acting_as(&admin)
        .json(json!({ "kind": "outline" }))
        .await;
    assert_eq!(outline_response.status().as_u16(), 200, "{}", outline_response.text());
    let outline_id = outline_response.json()["id"].as_i64().expect("outline id");
    assert_ne!(outline_id, first_id);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let repeated_outline = app
        .post(&url)
        .acting_as(&admin)
        .json(json!({ "kind": "outline" }))
        .await;
    assert_eq!(repeated_outline.status().as_u16(), 200);
    assert_eq!(repeated_outline.json()["id"].as_i64(), Some(outline_id));
    assert_eq!(calls.load(Ordering::SeqCst), 2, "saved outline is reused");

    let rows = chapter_rows(&app, topic_id).await?;
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows.iter()
            .map(|row| (row.kind.as_str(), row.objective_key.as_str(), row.state.as_str()))
            .collect::<Vec<_>>(),
        [("lesson", "write a join", "ready"), ("outline", "", "ready")]
    );
    let stored_chapter = app
        .scope(async || KnowledgeChapter::find(first_id).await)
        .await?
        .expect("model chapter");
    assert_eq!(stored_chapter.kind, ChapterKind::Lesson);
    assert_eq!(stored_chapter.state, ChapterState::Ready);
    assert!(matches!(stored_chapter.parsed_content(), Some(Content::Lesson(_))));

    let other = app
        .post(&url)
        .acting_as(&admin)
        .json(json!({ "kind": "lesson", "objective": "Index tuning" }))
        .await;
    assert_eq!(other.status().as_u16(), 200, "{}", other.text());
    let other_id = other.json()["id"].as_i64().expect("second lesson id");
    assert_ne!(other_id, first_id);
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    let follow_up = app
        .post(&url)
        .acting_as(&admin)
        .json(json!({ "kind": "lesson", "objective": "Isolation levels" }))
        .await;
    assert_eq!(follow_up.status().as_u16(), 200, "{}", follow_up.text());
    let follow_up_id = follow_up.json()["id"].as_i64().expect("follow-up id");
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    let r = chapter_row(&app, topic_id, "isolation levels").await?;
    assert_eq!(r.objective, "Isolation levels");

    let captured: Vec<CapturedRequest> = requests.try_iter().collect();
    assert_eq!(captured.len(), 4);
    let last_data = chapter_prompt_data(&captured[3].body);
    assert_eq!(last_data["topic"], "PostgreSQL");
    assert_eq!(last_data["objective"], "Isolation levels");
    assert_eq!(last_data.as_object().unwrap().len(), 3);
    let titles: Vec<&str> = last_data["titles"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    assert!(titles.contains(&"Write a JOIN"));
    assert!(titles.contains(&"Transactions"));
    assert!(titles.len() <= 12);
    let unique_titles: HashSet<String> = titles.iter().map(|title| key(title)).collect();
    assert_eq!(unique_titles.len(), titles.len(), "titles must be unique: {titles:?}");
    assert!(!captured[3].body.to_string().contains("SECOND_LESSON_BODY_CANARY"));

    let page = app
        .get(format!("/admin/knowledge-vault/topics/{topic_id}?chapter={first_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let props = page.page().props.clone();
    assert_eq!(props["outline"]["id"], outline_id);
    assert_eq!(props["outline"]["state"], "ready");
    assert_eq!(props["outline"]["model"], "knowledge-test");
    assert!(props["outline"]["generated_at"].is_string());
    let objectives = props["outline"]["objectives"].as_array().unwrap();
    assert_eq!(
        objectives
            .iter()
            .map(|entry| entry["objective"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["Write a JOIN", "Index tuning", "Transactions"]
    );
    assert_eq!(objectives[0]["chapter_id"], first_id);
    assert_eq!(objectives[1]["chapter_id"], other_id);
    assert_eq!(objectives[2]["chapter_id"], serde_json::Value::Null);
    let chapters = props["chapters"].as_array().unwrap();
    assert_eq!(chapters.len(), 4);
    for chapter in chapters {
        let keys: HashSet<&str> = chapter.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            HashSet::from(["id", "kind", "objective", "state", "title", "revision"])
        );
    }
    let follow_meta = chapters
        .iter()
        .find(|chapter| chapter["id"] == follow_up_id)
        .expect("follow-up metadata");
    assert_eq!(follow_meta["kind"], "lesson");
    assert_eq!(follow_meta["objective"], "Isolation levels");
    assert_eq!(follow_meta["state"], "ready");
    assert!(
        objectives.iter().all(|entry| entry["objective"] != "Isolation levels"),
        "follow-ups stay outside the outline"
    );

    let serialized = serde_json::to_string(&props)?;
    assert!(serialized.contains("EARLIER_LESSON_BODY_CANARY"));
    assert!(!serialized.contains("SECOND_LESSON_BODY_CANARY"));
    assert!(!serialized.contains("FOLLOW_UP_BODY_CANARY"));
    for forbidden in ["\"attempt\"", "\"started_at\"", "\"objective_key\""] {
        assert!(!serialized.contains(forbidden), "{forbidden}");
    }

    let unselected = app
        .get(format!("/admin/knowledge-vault/topics/{topic_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    assert!(unselected.page().props["chapter"].is_null());
    let unselected_serialized = serde_json::to_string(&unselected.page().props)?;
    assert!(!unselected_serialized.contains("EARLIER_LESSON_BODY_CANARY"));
    assert!(!unselected_serialized.contains("SECOND_LESSON_BODY_CANARY"));
    assert!(!unselected_serialized.contains("FOLLOW_UP_BODY_CANARY"));
    assert!(!unselected_serialized.contains("\"attempt\""));
    assert!(!unselected_serialized.contains("\"started_at\""));

    let links_after: u64 = app
        .scope(async || db::table("knowledge_topic_pipeline").count().await)
        .await?;
    assert_eq!(links_after, links_before, "reading or claiming never creates job links");
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_chapter_lease(_app: Application) -> laravel::Result<()> {
    let (arrived_tx, arrived_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let arrived_tx = std::sync::Mutex::new(Some(arrived_tx));
    let release_rx = std::sync::Mutex::new(Some(release_rx));

    let (base, _requests, calls) = counted_chapter_server(move |call, _body| match call {
        0 => (
            500,
            "application/json",
            json!({ "error": { "message": "UPSTREAM_SECRET_CANARY" } }).to_string(),
        ),
        1 => (
            200,
            "application/json",
            chapter_chat_body(&chapter_lesson_json("First attempt")),
        ),
        2 => {
            arrived_tx.lock().unwrap().take().unwrap().send(()).unwrap();
            release_rx
                .lock()
                .unwrap()
                .take()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .unwrap();
            (
                200,
                "application/json",
                chapter_chat_body(&chapter_lesson_json("Late attempt")),
            )
        }
        _ => (500, "application/json", "{}".to_string()),
    });
    let (second_base, _second_requests, second_calls) = counted_chapter_server(|_call, _body| {
        (
            200,
            "application/json",
            chapter_chat_body(&chapter_lesson_json("Second attempt")),
        )
    });

    let (database, app) = chapter_setup(&base).await?;
    let retry_app = database.app(Some(&base));
    let second_retry_app = database.app(Some(&second_base));

    let (admin, topic_id) = app
        .scope(async || -> laravel::Result<(User, i64)> {
            let admin = User::factory().admin().create().await?;
            let catalog = Catalog::load().await?;
            Ok((admin, catalog.lookup("Rust").unwrap().id))
        })
        .await?;
    let url = format!("/admin/knowledge-vault/topics/{topic_id}/chapters");
    let objective_key = key("Borrow shared data");

    let failed = app
        .post(&url)
        .acting_as(&admin)
        .json(json!({ "kind": "lesson", "objective": "Borrow shared data" }))
        .await;
    assert_eq!(failed.status().as_u16(), 502);
    let failed_message = failed.json()["message"].as_str().unwrap_or_default().to_string();
    assert!(!failed_message.is_empty());
    assert!(!failed_message.contains("UPSTREAM_SECRET_CANARY"));
    assert!(!failed.text().contains("UPSTREAM_SECRET_CANARY"));
    let row = chapter_row(&app, topic_id, &objective_key).await?;
    assert_eq!(row.state, "failed");
    assert_eq!(row.attempt, 1);
    assert!(row.content.is_none());
    assert!(row.model.is_none());
    assert!(row.generated_at.is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let retried = retry_app
        .post(&url)
        .acting_as(&admin)
        .json(json!({ "kind": "lesson", "objective": "Borrow shared data" }))
        .await;
    assert_eq!(retried.status().as_u16(), 200, "{}", retried.text());
    let chapter_id = retried.json()["id"].as_i64().unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let row = chapter_row(&app, topic_id, &objective_key).await?;
    assert_eq!(row.id, chapter_id);
    assert_eq!(row.state, "ready");
    assert_eq!(row.attempt, 2);
    assert!(row.started_at.is_some());
    let first_content: serde_json::Value = serde_json::from_str(row.content.as_deref().unwrap())?;
    assert_eq!(first_content["solution"], "First attempt");

    let expired_started_at = laravel::now().minus(300.seconds()).timestamp();
    let chapter_id_text = chapter_id;
    app.scope(async || -> laravel::Result<()> {
        db::query!(
            "UPDATE knowledge_chapters SET state = 'pending', attempt = 5, started_at = {expired_started_at}, content = NULL, model = NULL, generated_at = NULL, updated_at = {expired_started_at} WHERE id = {chapter_id_text}"
        )
        .update()
        .await?;
        Ok(())
    })
    .await?;

    let expired_page = app
        .get(format!("/admin/knowledge-vault/topics/{topic_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    expired_page
        .has_count("chapters", 1)
        .equals("chapters.0.state", "retryable");
    let direct = app
        .get(format!("/admin/knowledge-vault/topics/{topic_id}?chapter={chapter_id}"))
        .acting_as(&admin)
        .await;
    assert_eq!(direct.status().as_u16(), 404);
    assert_eq!(calls.load(Ordering::SeqCst), 2, "GET never calls the provider");
    let row = chapter_row(&app, topic_id, &objective_key).await?;
    assert_eq!(row.state, "pending");
    assert_eq!(row.attempt, 5, "GET never recovers or starts a claim");

    let late_request = retry_app
        .post(&url)
        .acting_as(&admin)
        .json(json!({ "kind": "lesson", "objective": "Borrow shared data" }));
    let late_task = tokio::spawn(async move { late_request.await });
    tokio::task::spawn_blocking(move || arrived_rx.recv_timeout(Duration::from_secs(10)))
        .await
        .unwrap()
        .expect("late provider request reached the server");
    let row = chapter_row(&app, topic_id, &objective_key).await?;
    assert_eq!(row.state, "pending");
    assert_eq!(row.attempt, 6, "explicit retry reclaims the expired attempt");

    app.scope(async || -> laravel::Result<()> {
        db::query!("UPDATE knowledge_chapters SET started_at = {expired_started_at} WHERE id = {chapter_id_text}")
            .update()
            .await?;
        Ok(())
    })
    .await?;

    let second = second_retry_app
        .post(&url)
        .acting_as(&admin)
        .json(json!({ "kind": "lesson", "objective": "Borrow shared data" }))
        .await;
    assert_eq!(second.status().as_u16(), 200, "{}", second.text());
    assert_eq!(calls.load(Ordering::SeqCst) + second_calls.load(Ordering::SeqCst), 4);
    let before_late = chapter_row(&app, topic_id, &objective_key).await?;
    assert_eq!(before_late.state, "ready");
    assert_eq!(before_late.attempt, 7);
    let before_content: serde_json::Value = serde_json::from_str(before_late.content.as_deref().unwrap())?;
    assert_eq!(before_content["solution"], "Second attempt");
    let before_snapshot = (
        before_late.state.clone(),
        before_late.attempt,
        before_late.content.clone(),
        before_late.model.clone(),
        before_late.generated_at,
    );

    release_tx.send(()).unwrap();
    let late_response = late_task.await.unwrap();
    assert_eq!(late_response.status().as_u16(), 502, "late success lost the lease");
    let after_late = chapter_row(&app, topic_id, &objective_key).await?;
    let after_snapshot = (
        after_late.state.clone(),
        after_late.attempt,
        after_late.content.clone(),
        after_late.model.clone(),
        after_late.generated_at,
    );
    let late_rows_updated = if before_snapshot == after_snapshot { 0 } else { 1 };
    assert_eq!(late_rows_updated, 0);
    let saved_content: serde_json::Value = serde_json::from_str(after_late.content.as_deref().unwrap())?;
    let saved_solution = saved_content["solution"].as_str().unwrap_or_default();
    assert_eq!(saved_solution, "Second attempt");
    assert_eq!(after_late.attempt, 7);
    assert_eq!(calls.load(Ordering::SeqCst) + second_calls.load(Ordering::SeqCst), 4);
    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_chapter_access(_app: Application) -> laravel::Result<()> {
    let (base, requests, calls) = counted_chapter_server(move |_call, body| {
        if chapter_is_outline(body) {
            return (
                200,
                "application/json",
                chapter_chat_body(&chapter_outline_json(&["Write a JOIN", "Index tuning", "Transactions"])),
            );
        }
        let data = chapter_prompt_data(body);
        let objective = data["objective"].as_str().unwrap_or_default();
        let solution = if objective == "Isolation levels" {
            "ACCESS_FOLLOWUP_BODY_CANARY"
        } else {
            "ACCESS_SELECTED_BODY_CANARY"
        };
        (
            200,
            "application/json",
            chapter_chat_body(&chapter_lesson_json(solution)),
        )
    });

    let (database, app) = chapter_setup(&base).await?;

    let (admin, member, postgres_id, rust_id, pending_id, dismissed_id, pipeline_id) = app
        .scope(async || -> laravel::Result<(User, User, i64, i64, i64, i64, i64)> {
            let admin = User::factory().admin().create().await?;
            let member = User::factory().create().await?;
            let catalog = Catalog::load().await?;
            let postgres = catalog.lookup("PostgreSQL").unwrap();
            let rust = catalog.lookup("Rust").unwrap();
            let pending = create!(KnowledgeTopic {
                name: "Pending Chapter Topic",
                category_id: category_id("Other").await,
                status: TopicStatus::Pending,
            })
            .await?;
            let dismissed = create!(KnowledgeTopic {
                name: "Dismissed Chapter Topic",
                category_id: category_id("Other").await,
                status: TopicStatus::Dismissed,
            })
            .await?;
            let job = knowledge_job(Some("Data Engineer"), Some("PostgreSQL required."));
            let (pipeline, scan) = evaluated_job(&job, "https://example.org/jobs/chapter-access").await?;
            knowledge_actions::replace(&catalog, &pipeline, &scan, &job, Some(&[]), true).await?;
            Ok((
                admin,
                member,
                postgres.id,
                rust.id,
                pending.id,
                dismissed.id,
                pipeline.id,
            ))
        })
        .await?;

    let url = format!("/admin/knowledge-vault/topics/{postgres_id}/chapters");
    let pending_url = format!("/admin/knowledge-vault/topics/{pending_id}/chapters");
    let dismissed_url = format!("/admin/knowledge-vault/topics/{dismissed_id}/chapters");

    app.post(&url)
        .form([("kind", "lesson"), ("objective", "Write a JOIN")])
        .await
        .assert_redirect_to("/admin/login");
    app.post(&url)
        .acting_as(&member)
        .json(json!({ "kind": "lesson", "objective": "Write a JOIN" }))
        .await
        .assert_status(404);
    let disabled = disabled_knowledge_app();
    disabled
        .post(&url)
        .acting_as(&admin)
        .json(json!({ "kind": "lesson", "objective": "Write a JOIN" }))
        .await
        .assert_status(404);
    app.post(&pending_url)
        .acting_as(&admin)
        .json(json!({ "kind": "outline" }))
        .await
        .assert_status(404);
    app.post(&dismissed_url)
        .acting_as(&admin)
        .json(json!({ "kind": "outline" }))
        .await
        .assert_status(404);
    app.get(format!("/admin/knowledge-vault/topics/{pending_id}"))
        .acting_as(&admin)
        .await
        .assert_status(404);

    app.post(&url)
        .acting_as(&admin)
        .json(json!({ "kind": "bogus", "objective": "Write a JOIN" }))
        .await
        .assert_status(422)
        .assert_invalid(&["kind"]);
    app.post(&url)
        .acting_as(&admin)
        .json(json!({ "kind": "lesson" }))
        .await
        .assert_status(422)
        .assert_invalid(&["objective"]);
    app.post(&url)
        .acting_as(&admin)
        .json(json!({ "kind": "lesson", "objective": "   " }))
        .await
        .assert_status(422)
        .assert_invalid(&["objective"]);
    app.post(&url)
        .acting_as(&admin)
        .json(json!({ "kind": "lesson", "objective": "x".repeat(161) }))
        .await
        .assert_status(422)
        .assert_invalid(&["objective"]);
    app.post(&url)
        .acting_as(&admin)
        .json(json!({ "kind": "outline", "objective": "Write a JOIN" }))
        .await
        .assert_status(422)
        .assert_invalid(&["objective"]);
    app.post(&url)
        .acting_as(&admin)
        .json(json!({ "kind": "outline", "objective": "   " }))
        .await
        .assert_status(422)
        .assert_invalid(&["objective"]);
    use app::actions::knowledge_chapters::normalize_objective;
    assert!(normalize_objective(Some(&"é".repeat(160))).unwrap().is_some());
    assert!(normalize_objective(Some(&"é".repeat(161))).is_err());
    assert!(normalize_objective(Some("   ")).is_err());
    assert_eq!(normalize_objective(None).unwrap(), None);

    let first = app
        .post(&url)
        .acting_as(&admin)
        .json(json!({ "kind": "lesson", "objective": "  Write a JOIN " }))
        .await;
    assert_eq!(first.status().as_u16(), 200, "{}", first.text());
    let first_body = first.json();
    let first_id = first_body["id"].as_i64().expect("first chapter id");
    assert_eq!(first_body.as_object().unwrap().len(), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let outline = app
        .post(&url)
        .acting_as(&admin)
        .json(json!({ "kind": "outline" }))
        .await;
    assert_eq!(outline.status().as_u16(), 200, "{}", outline.text());
    let outline_id = outline.json()["id"].as_i64().expect("outline id");
    assert_ne!(outline_id, first_id);
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    let follow_up = app
        .post(&url)
        .acting_as(&admin)
        .json(json!({ "kind": "lesson", "objective": "Isolation levels" }))
        .await;
    assert_eq!(follow_up.status().as_u16(), 200, "{}", follow_up.text());
    let follow_up_id = follow_up.json()["id"].as_i64().expect("follow-up id");
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    app.get(format!("/admin/knowledge-vault/topics/{rust_id}?chapter={first_id}"))
        .acting_as(&admin)
        .await
        .assert_status(404);
    app.get(format!("/admin/knowledge-vault/topics/{rust_id}?chapter={first_id}"))
        .acting_as(&member)
        .await
        .assert_status(404);

    app.scope(async || -> laravel::Result<()> {
        Pipeline::find_or_fail(pipeline_id).await?.delete().await?;
        Ok(())
    })
    .await?;
    app.scope(async || -> laravel::Result<()> {
        assert_eq!(db::table("pipelines").count().await?, 0);
        assert_eq!(db::table("scans").count().await?, 0);
        assert_eq!(db::table("knowledge_extractions").count().await?, 0);
        assert_eq!(db::table("knowledge_topic_pipeline").count().await?, 0);
        assert_eq!(db::table("knowledge_chapters").count().await?, 3);
        Ok(())
    })
    .await?;

    let no_ai = database.app(None);
    let calls_before_no_ai = calls.load(Ordering::SeqCst);
    let page = no_ai
        .get(format!(
            "/admin/knowledge-vault/topics/{postgres_id}?chapter={first_id}"
        ))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    page.equals("chapter.id", first_id)
        .equals("chapter.kind", "lesson")
        .equals("chapter.objective", "Write a JOIN")
        .equals("chapter.content.kind", "lesson")
        .equals("chapter.content.solution", "ACCESS_SELECTED_BODY_CANARY")
        .equals("chapter.model", "knowledge-test")
        .equals("ai_configured", false)
        .equals("outline.state", "ready")
        .equals("outline.model", "knowledge-test")
        .equals("outline.objectives.0.objective", "Write a JOIN")
        .equals("outline.objectives.0.chapter_id", first_id)
        .equals("outline.objectives.1.objective", "Index tuning")
        .equals("outline.objectives.1.chapter_id", serde_json::Value::Null)
        .equals("outline.objectives.2.objective", "Transactions")
        .equals("outline.objectives.2.chapter_id", serde_json::Value::Null)
        .equals("chapters.0.id", first_id)
        .equals("chapters.0.kind", "lesson")
        .equals("chapters.0.objective", "Write a JOIN")
        .equals("chapters.0.state", "ready")
        .equals("chapters.1.id", outline_id)
        .equals("chapters.1.kind", "outline")
        .equals("chapters.1.objective", serde_json::Value::Null)
        .equals("chapters.1.state", "ready");
    let props = page.page().props.clone();
    assert!(props["chapter"]["generated_at"].is_string());
    assert!(props["outline"]["generated_at"].is_string());
    let chapters = props["chapters"].as_array().unwrap();
    assert_eq!(chapters.len(), 3);
    assert!(
        chapters
            .iter()
            .any(|chapter| chapter["id"] == follow_up_id && chapter["objective"] == "Isolation levels")
    );
    let serialized = serde_json::to_string(&props)?;
    assert!(serialized.contains("ACCESS_SELECTED_BODY_CANARY"));
    assert!(!serialized.contains("ACCESS_FOLLOWUP_BODY_CANARY"));
    for forbidden in ["\"attempt\"", "\"started_at\"", "\"objective_key\""] {
        assert!(!serialized.contains(forbidden), "{forbidden}");
    }

    let no_chapter = no_ai
        .get(format!("/admin/knowledge-vault/topics/{postgres_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    assert!(no_chapter.page().props["chapter"].is_null());
    let no_chapter_serialized = serde_json::to_string(&no_chapter.page().props)?;
    assert!(!no_chapter_serialized.contains("ACCESS_SELECTED_BODY_CANARY"));
    assert!(!no_chapter_serialized.contains("ACCESS_FOLLOWUP_BODY_CANARY"));

    let cached = no_ai
        .post(&url)
        .acting_as(&admin)
        .json(json!({ "kind": "lesson", "objective": "write a join" }))
        .await;
    assert_eq!(
        cached.status().as_u16(),
        200,
        "ready rows return before provider config"
    );
    assert_eq!(cached.json()["id"].as_i64(), Some(first_id));
    let cached_outline = no_ai
        .post(&url)
        .acting_as(&admin)
        .json(json!({ "kind": "outline" }))
        .await;
    assert_eq!(cached_outline.status().as_u16(), 200);
    assert_eq!(cached_outline.json()["id"].as_i64(), Some(outline_id));

    no_ai
        .scope(async || -> laravel::Result<()> {
            let corrupt = "not json ACCESS_CORRUPT_CANARY".to_string();
            db::query!("UPDATE knowledge_chapters SET content = {corrupt} WHERE id = {follow_up_id}")
                .update()
                .await?;
            Ok(())
        })
        .await?;
    let corrupt_direct = no_ai
        .get(format!(
            "/admin/knowledge-vault/topics/{postgres_id}?chapter={follow_up_id}"
        ))
        .acting_as(&admin)
        .await;
    assert_eq!(corrupt_direct.status().as_u16(), 404);
    assert!(!corrupt_direct.text().contains("ACCESS_CORRUPT_CANARY"));
    let corrupt_page = no_ai
        .get(format!("/admin/knowledge-vault/topics/{postgres_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    assert!(!serde_json::to_string(&corrupt_page.page().props)?.contains("ACCESS_CORRUPT_CANARY"));

    let unavailable = no_ai
        .post(&url)
        .acting_as(&admin)
        .json(json!({ "kind": "lesson", "objective": "Missing key objective" }))
        .await;
    assert_eq!(unavailable.status().as_u16(), 503);
    let unavailable_message = unavailable.json()["message"].as_str().unwrap_or_default().to_string();
    assert!(!unavailable_message.is_empty());
    assert!(!unavailable_message.contains("AI_API_KEY"));
    let failed_row = chapter_row(&no_ai, postgres_id, &key("Missing key objective")).await?;
    assert_eq!(failed_row.state, "failed");
    assert_eq!(failed_row.attempt, 1);
    assert!(failed_row.content.is_none());

    let additional_calls = calls.load(Ordering::SeqCst) - calls_before_no_ai;
    assert_eq!(additional_calls, 0);
    let captured: Vec<CapturedRequest> = requests.try_iter().collect();
    assert_eq!(captured.len(), 3);
    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_chapter_corrupt_ready_retry(_app: Application) -> laravel::Result<()> {
    let (base, _requests, calls) = counted_chapter_server(|call, _body| {
        let solution = match call {
            0 => "Original",
            1 => "Recovered malformed",
            2 => "Recovered wrong kind",
            3 => "Recovered validation",
            4 => "Recovered unknown state",
            _ => "Unexpected attempt",
        };
        (
            200,
            "application/json",
            chapter_chat_body(&chapter_lesson_json(solution)),
        )
    });
    let (database, app) = chapter_setup(&base).await?;
    let _second_app = database.app(Some(&base));
    let (admin, topic_id) = app
        .scope(async || -> laravel::Result<(User, i64)> {
            let admin = User::factory().admin().create().await?;
            let catalog = Catalog::load().await?;
            Ok((admin, catalog.lookup("PostgreSQL").unwrap().id))
        })
        .await?;
    let url = format!("/admin/knowledge-vault/topics/{topic_id}/chapters");
    let show_url = format!("/admin/knowledge-vault/topics/{topic_id}");
    let objective_key = key("Write a JOIN");

    let first = app
        .post(&url)
        .acting_as(&admin)
        .json(json!({ "kind": "lesson", "objective": "Write a JOIN" }))
        .await;
    assert_eq!(first.status().as_u16(), 200, "{}", first.text());
    let chapter_id = first.json()["id"].as_i64().expect("chapter id");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let saved = chapter_row(&app, topic_id, &objective_key).await?;
    assert_eq!(saved.state, "ready");
    assert_eq!(saved.attempt, 1);

    let corruptions: [(&str, &str, i64); 3] = [
        ("not json", "Recovered malformed", 2),
        (
            r#"{"kind":"outline","objectives":["Write a JOIN"]}"#,
            "Recovered wrong kind",
            3,
        ),
        (
            r#"{"kind":"lesson","explanation":"x","examples":[],"exercise":"y","solution":"z"}"#,
            "Recovered validation",
            4,
        ),
    ];
    for (corrupt, expected_solution, expected_attempt) in corruptions {
        app.scope(async || -> laravel::Result<()> {
            let corrupt = corrupt.to_string();
            db::query!("UPDATE knowledge_chapters SET content = {corrupt} WHERE id = {chapter_id}")
                .update()
                .await?;
            Ok(())
        })
        .await?;

        let page = app.get(&show_url).acting_as(&admin).await.assert_ok().assert_inertia();
        page.equals("chapters.0.state", "failed");
        app.get(format!("{show_url}?chapter={chapter_id}"))
            .acting_as(&admin)
            .await
            .assert_status(404);

        let retried = app
            .post(&url)
            .acting_as(&admin)
            .json(json!({ "kind": "lesson", "objective": "Write a JOIN" }))
            .await;
        assert_eq!(retried.status().as_u16(), 200, "{}", retried.text());
        assert_eq!(retried.json()["id"].as_i64(), Some(chapter_id));
        assert_eq!(
            calls.load(Ordering::SeqCst),
            expected_attempt as usize,
            "explicit retry must generate once for corrupt content {corrupt}"
        );
        let row = chapter_row(&app, topic_id, &objective_key).await?;
        assert_eq!(row.state, "ready");
        assert_eq!(row.attempt, expected_attempt);
        let content: serde_json::Value = serde_json::from_str(row.content.as_deref().unwrap())?;
        assert_eq!(content["solution"], expected_solution);
    }

    app.scope(async || -> laravel::Result<()> {
        db::query!("PRAGMA ignore_check_constraints = ON").statement().await?;
        db::query!("UPDATE knowledge_chapters SET state = 'mystery' WHERE id = {chapter_id}")
            .update()
            .await?;
        db::query!("PRAGMA ignore_check_constraints = OFF").statement().await?;
        Ok(())
    })
    .await?;

    let page = app.get(&show_url).acting_as(&admin).await.assert_ok().assert_inertia();
    page.equals("chapters.0.state", "failed");
    let retried = app
        .post(&url)
        .acting_as(&admin)
        .json(json!({ "kind": "lesson", "objective": "Write a JOIN" }))
        .await;
    assert_eq!(retried.status().as_u16(), 200, "{}", retried.text());
    assert_eq!(retried.json()["id"].as_i64(), Some(chapter_id));
    assert_eq!(calls.load(Ordering::SeqCst), 5);
    let row = chapter_row(&app, topic_id, &objective_key).await?;
    assert_eq!(row.state, "ready");
    assert_eq!(row.attempt, 5);
    let content: serde_json::Value = serde_json::from_str(row.content.as_deref().unwrap())?;
    assert_eq!(content["solution"], "Recovered unknown state");
    Ok(())
}

#[test]
fn knowledge_chapter_content_parser_shared() {
    use app::services::knowledge::handbook::{self, Content};
    let lesson = json!({
        "kind": "lesson",
        "explanation": "A lesson explanation.",
        "examples": [{ "explanation": "A worked example.", "code": "SELECT 1;" }],
        "exercise": "Try the query.",
        "solution": "Solution"
    })
    .to_string();
    let parsed = handbook::parse_stored(&lesson, "lesson").expect("valid lesson");
    assert_eq!(parsed.kind(), "lesson");
    assert!(matches!(parsed, Content::Lesson(_)));
    assert!(handbook::parse_stored(&lesson, "outline").is_none());
    assert!(handbook::parse_stored("not json", "lesson").is_none());
    assert!(handbook::parse_stored(r#"{"kind":"outline","objectives":[]}"#, "outline").is_none());
    assert!(
        handbook::parse_stored(
            r#"{"kind":"lesson","explanation":"x","examples":[],"exercise":"y","solution":"z"}"#,
            "lesson"
        )
        .is_none()
    );
    let value: Content = serde_json::from_str(&lesson).unwrap();
    assert!(handbook::checked(value.clone(), "lesson").is_some());
    assert!(handbook::checked(value, "outline").is_none());
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_management_manual_lesson(_app: Application) -> laravel::Result<()> {
    let (base, _requests, calls) = counted_chapter_server(|_, _| (500, "application/json", "{}".to_string()));
    let (database, setup_app) = chapter_setup(&base).await?;
    let manual_app = database.app(None);
    let (admin, topic_id) = setup_app
        .scope(async || -> laravel::Result<(User, i64)> {
            let admin = User::factory().admin().create().await?;
            let catalog = Catalog::load().await?;
            Ok((admin, catalog.lookup("Rust").unwrap().id))
        })
        .await?;
    let url = "/admin/knowledge-vault/lessons";
    let manual_lesson = || {
        lesson_content_json(
            "Explain vector embeddings.",
            vec![lesson_example("Embed a vector.", Some("    return x\n"))],
            "Try embedding a word.",
            "The vector is returned.",
        )
    };
    let created = manual_app
        .post(url)
        .acting_as(&admin)
        .json(lesson_body(
            topic_id,
            "  Vector embeddings  ",
            None,
            None,
            manual_lesson(),
        ))
        .await;
    created.assert_redirect();
    let row = chapter_row(&setup_app, topic_id, &key("Vector embeddings")).await?;
    created.assert_redirect_to(format!(
        "/admin/knowledge-vault/topics/{topic_id}?chapter={}#handbook-chapter-heading",
        row.id
    ));
    assert_eq!(row.objective, "Vector embeddings");
    assert_eq!(row.title.as_deref(), Some("Vector embeddings"));
    assert_eq!(row.authorship, "manual");
    assert!(row.model.is_none() && row.generated_at.is_none());
    assert!(row.started_at.is_none());
    assert!(row.edited_at.is_none());
    assert_eq!(row.revision, 1);
    assert_eq!(stored_lesson(&row).examples[0].code.as_deref(), Some("    return x\n"));
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    let lesson_id = row.id;
    let renamed = manual_app
        .patch(format!("/admin/knowledge-vault/lessons/{lesson_id}"))
        .acting_as(&admin)
        .json(lesson_body(
            topic_id,
            "Vector spaces",
            Some("Vector embeddings"),
            Some(row.revision),
            manual_lesson(),
        ))
        .await;
    renamed.assert_redirect();
    renamed.assert_redirect_to(format!(
        "/admin/knowledge-vault/topics/{topic_id}?chapter={lesson_id}#handbook-chapter-heading"
    ));
    let saved = chapter_row(&setup_app, topic_id, &key("Vector embeddings")).await?;
    let reopened = setup_app
        .scope(async move || KnowledgeChapter::find_or_fail(lesson_id).await)
        .await?;
    let stored = match reopened.parsed_content() {
        Some(Content::Lesson(lesson)) => lesson,
        _ => panic!("manual lesson content must reopen"),
    };
    let example = &stored.examples[0];
    assert_eq!(saved.objective_key, key("Vector embeddings"));
    assert_eq!(saved.objective, "Vector embeddings");
    assert_eq!(saved.title.as_deref(), Some("Vector spaces"));
    assert_eq!(saved.authorship, "manual");
    assert_eq!(example.code.as_deref(), Some("    return x\n"));
    assert!(saved.model.is_none() && saved.generated_at.is_none());
    assert!(saved.edited_at.is_none());
    assert_eq!(saved.revision, row.revision + 1);
    assert_eq!(saved.created_at, row.created_at);
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    let changed_objective = manual_app
        .patch(format!("/admin/knowledge-vault/lessons/{lesson_id}"))
        .acting_as(&admin)
        .json(lesson_body(
            topic_id,
            "Vector spaces",
            Some("Another objective"),
            Some(saved.revision),
            manual_lesson(),
        ))
        .await;
    changed_objective.assert_status(422).assert_invalid(&["objective"]);
    assert_eq!(
        chapter_row(&setup_app, topic_id, &key("Vector embeddings")).await?,
        saved
    );

    let long_title = "é".repeat(160);
    let long_title_body = lesson_body(topic_id, &long_title, None, None, manual_lesson());
    manual_app
        .post(url)
        .acting_as(&admin)
        .json(long_title_body)
        .await
        .assert_redirect();
    manual_app
        .post(url)
        .acting_as(&admin)
        .json(lesson_body(topic_id, &"é".repeat(161), None, None, manual_lesson()))
        .await
        .assert_status(422)
        .assert_invalid(&["title"]);
    let long_objective = "ü".repeat(160);
    manual_app
        .post(url)
        .acting_as(&admin)
        .json(lesson_body(
            topic_id,
            "Objective boundary",
            Some(long_objective.as_str()),
            None,
            manual_lesson(),
        ))
        .await
        .assert_redirect();
    manual_app
        .post(url)
        .acting_as(&admin)
        .json(lesson_body(
            topic_id,
            "Objective boundary over",
            Some(&"é".repeat(161)),
            None,
            manual_lesson(),
        ))
        .await
        .assert_status(422)
        .assert_invalid(&["objective"]);

    let one_example = lesson_content_json(
        "One example.",
        vec![lesson_example("Only example.", None)],
        "Try.",
        "Done.",
    );
    manual_app
        .post(url)
        .acting_as(&admin)
        .json(lesson_body(topic_id, "One example objective", None, None, one_example))
        .await
        .assert_redirect();
    let three_examples = lesson_content_json(
        "Three examples.",
        vec![
            lesson_example("First example.", None),
            lesson_example("Second example.", Some("code();")),
            lesson_example("Third example.", None),
        ],
        "Try.",
        "Done.",
    );
    manual_app
        .post(url)
        .acting_as(&admin)
        .json(lesson_body(
            topic_id,
            "Three examples objective",
            None,
            None,
            three_examples,
        ))
        .await
        .assert_redirect();
    let four_examples = lesson_content_json(
        "Four examples.",
        vec![
            lesson_example("First.", None),
            lesson_example("Second.", None),
            lesson_example("Third.", None),
            lesson_example("Fourth.", None),
        ],
        "Try.",
        "Done.",
    );
    manual_app
        .post(url)
        .acting_as(&admin)
        .json(lesson_body(
            topic_id,
            "Four examples objective",
            None,
            None,
            four_examples,
        ))
        .await
        .assert_status(422)
        .assert_invalid(&["vault_lesson.examples"]);
    manual_app
        .post(url)
        .acting_as(&admin)
        .json(lesson_body(
            topic_id,
            "No examples objective",
            None,
            None,
            lesson_content_json("No examples.", vec![], "Try.", "Done."),
        ))
        .await
        .assert_status(422)
        .assert_invalid(&["vault_lesson.examples"]);

    for (field, body) in [
        ("title", lesson_body(topic_id, "   ", None, None, manual_lesson())),
        (
            "vault_lesson.explanation",
            lesson_body(
                topic_id,
                "Blank explanation",
                None,
                None,
                lesson_content_json("   ", vec![lesson_example("Example.", None)], "Try.", "Done."),
            ),
        ),
        (
            "vault_lesson.exercise",
            lesson_body(
                topic_id,
                "Blank exercise",
                None,
                None,
                lesson_content_json("Explain.", vec![lesson_example("Example.", None)], "\n", "Done."),
            ),
        ),
        (
            "vault_lesson.solution",
            lesson_body(
                topic_id,
                "Blank solution",
                None,
                None,
                lesson_content_json("Explain.", vec![lesson_example("Example.", None)], "Try.", "  "),
            ),
        ),
        (
            "vault_lesson.examples.0.explanation",
            lesson_body(
                topic_id,
                "Blank example explanation",
                None,
                None,
                lesson_content_json("Explain.", vec![lesson_example("   ", None)], "Try.", "Done."),
            ),
        ),
    ] {
        manual_app
            .post(url)
            .acting_as(&admin)
            .json(body)
            .await
            .assert_status(422)
            .assert_invalid(&[field]);
    }
    for code in ["", "   ", "\n"] {
        manual_app
            .post(url)
            .acting_as(&admin)
            .json(lesson_body(
                topic_id,
                "Blank code",
                None,
                None,
                lesson_content_json(
                    "Explain.",
                    vec![lesson_example("Example.", Some(code))],
                    "Try.",
                    "Done.",
                ),
            ))
            .await
            .assert_status(422)
            .assert_invalid(&["vault_lesson.examples.0.code"]);
    }
    manual_app
        .post(url)
        .acting_as(&admin)
        .json(lesson_body(
            topic_id,
            "Omitted code objective",
            None,
            None,
            lesson_content_json("Explain.", vec![lesson_example("Example.", None)], "Try.", "Done."),
        ))
        .await
        .assert_redirect();
    manual_app
        .post(url)
        .acting_as(&admin)
        .json(lesson_body(
            topic_id,
            "Padded prose objective",
            None,
            None,
            lesson_content_json(
                "  Padded explanation.\n",
                vec![lesson_example("  Padded example.  ", Some("    return x\n"))],
                "  Padded exercise.  ",
                "  Padded solution.  ",
            ),
        ))
        .await
        .assert_redirect();
    let padded = chapter_row(&setup_app, topic_id, &key("Padded prose objective")).await?;
    let padded_lesson = stored_lesson(&padded);
    assert_eq!(padded_lesson.explanation, "  Padded explanation.\n");
    assert_eq!(padded_lesson.examples[0].explanation, "  Padded example.  ");
    assert_eq!(padded_lesson.examples[0].code.as_deref(), Some("    return x\n"));
    assert_eq!(padded_lesson.exercise, "  Padded exercise.  ");
    assert_eq!(padded_lesson.solution, "  Padded solution.  ");
    let mut form = lesson_form(topic_id, "Form lesson objective", None, None, "Form solution.");
    form.insert(
        "vault_lesson[examples][0][code]".to_string(),
        "    return x\n".to_string(),
    );
    manual_app
        .post(url)
        .acting_as(&admin)
        .form(form)
        .await
        .assert_redirect();
    let form_row = chapter_row(&setup_app, topic_id, &key("Form lesson objective")).await?;
    assert_eq!(
        stored_lesson(&form_row).examples[0].code.as_deref(),
        Some("    return x\n")
    );

    for (label, field) in [
        ("explanation", "vault_lesson.explanation"),
        ("exercise", "vault_lesson.exercise"),
        ("solution", "vault_lesson.solution"),
        ("example explanation", "vault_lesson.examples.0.explanation"),
        ("code", "vault_lesson.examples.0.code"),
    ] {
        for (length, accepted) in [(8_000usize, true), (8_001usize, false)] {
            let big = "é".repeat(length);
            let examples = |code: Option<&str>| vec![lesson_example("Example.", code)];
            let content = match label {
                "explanation" => lesson_content_json(&big, examples(Some("x")), "Try.", "Done."),
                "exercise" => lesson_content_json("Explain.", examples(Some("x")), &big, "Done."),
                "solution" => lesson_content_json("Explain.", examples(Some("x")), "Try.", &big),
                "example explanation" => {
                    lesson_content_json("Explain.", vec![lesson_example(&big, None)], "Try.", "Done.")
                }
                "code" => lesson_content_json("Explain.", examples(Some(&big)), "Try.", "Done."),
                _ => unreachable!(),
            };
            let title = format!("Boundary {label} {length}");
            let response = manual_app
                .post(url)
                .acting_as(&admin)
                .json(lesson_body(topic_id, &title, None, None, content))
                .await;
            if accepted {
                response.assert_redirect();
            } else {
                response.assert_status(422).assert_invalid(&[field]);
            }
        }
    }

    let forged = lesson_body(topic_id, "Forged fields", None, None, manual_lesson());
    for field in ["authorship", "model", "generated_at", "edited_at", "attempt", "state"] {
        let mut body = forged.clone();
        body[field] = json!("forged");
        manual_app
            .post(url)
            .acting_as(&admin)
            .json(body)
            .await
            .assert_status(422)
            .assert_invalid(&[field]);
    }
    let mut nested_model = forged.clone();
    nested_model["vault_lesson"]["model"] = json!("forged-model");
    manual_app
        .post(url)
        .acting_as(&admin)
        .json(nested_model)
        .await
        .assert_status(422)
        .assert_invalid(&["vault_lesson.model"]);
    let mut nested_author = forged;
    nested_author["vault_lesson"]["examples"][0]["authorship"] = json!("generated");
    manual_app
        .post(url)
        .acting_as(&admin)
        .json(nested_author)
        .await
        .assert_status(422)
        .assert_invalid(&["vault_lesson.examples.0.authorship"]);
    let forged_rows: u64 = setup_app
        .scope(async || {
            db::table("knowledge_chapters")
                .filter(db::col("title").eq("Forged fields"))
                .count()
                .await
        })
        .await?;
    assert_eq!(forged_rows, 0);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_management_lesson_conflicts(_app: Application) -> laravel::Result<()> {
    use laravel::time::ToSpan;

    struct Gate {
        arrived: std::sync::Mutex<Option<std::sync::mpsc::Sender<()>>>,
        release: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    }

    impl Gate {
        fn new() -> (Arc<Gate>, std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
            let (arrived_tx, arrived_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            (
                Arc::new(Self {
                    arrived: std::sync::Mutex::new(Some(arrived_tx)),
                    release: std::sync::Mutex::new(Some(release_rx)),
                }),
                arrived_rx,
                release_tx,
            )
        }

        fn wait(&self) {
            self.arrived.lock().unwrap().take().unwrap().send(()).unwrap();
            self.release
                .lock()
                .unwrap()
                .take()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .unwrap();
        }
    }

    let (gate0, arrived0, release0) = Gate::new();
    let (gate1, arrived1, release1) = Gate::new();
    let (gate2, arrived2, release2) = Gate::new();
    let (gate3, arrived3, release3) = Gate::new();
    let (base, requests, calls) = counted_chapter_server(move |call, _body| match call {
        0 => {
            gate0.wait();
            (
                200,
                "application/json",
                chapter_chat_body(&chapter_lesson_json("LATE_SUCCESS_BODY")),
            )
        }
        1 => {
            gate1.wait();
            (500, "application/json", "{}".to_string())
        }
        2 => {
            gate2.wait();
            (
                200,
                "application/json",
                chapter_chat_body(&chapter_lesson_json("LATE_ARCHIVED_SUCCESS_BODY")),
            )
        }
        3 => {
            gate3.wait();
            (500, "application/json", "{}".to_string())
        }
        _ => (
            200,
            "application/json",
            chapter_chat_body(&chapter_lesson_json("PROMPT_LESSON_BODY")),
        ),
    });
    let (database, app) = chapter_setup(&base).await?;
    let retry_app = database.app(Some(&base));
    let no_key_app = database.app(None);
    let (admin, topic_id) = app
        .scope(async || -> laravel::Result<(User, i64)> {
            let admin = User::factory().admin().create().await?;
            let catalog = Catalog::load().await?;
            Ok((admin, catalog.lookup("Rust").unwrap().id))
        })
        .await?;
    app.freeze_time();
    let frozen_now = app.scope(async || laravel::now().timestamp()).await;
    retry_app.travel_to(frozen_now);
    let lessons_url = "/admin/knowledge-vault/lessons";
    let chapters_url = format!("/admin/knowledge-vault/topics/{topic_id}/chapters");
    let manual_payload = |title: &str, solution: &str| {
        lesson_body(
            topic_id,
            title,
            Some(title),
            None,
            lesson_content_json("Explain.", vec![lesson_example("Example.", None)], "Try.", solution),
        )
    };

    app.post(lessons_url)
        .acting_as(&admin)
        .json(manual_payload("Duplicate objective", "FIRST_MANUAL_BODY"))
        .await
        .assert_redirect();
    app.post(lessons_url)
        .acting_as(&admin)
        .json(manual_payload("Duplicate objective", "SECOND_MANUAL_BODY"))
        .await
        .assert_status(422)
        .assert_invalid(&["objective"]);
    let rows_for_objective = objective_rows(&app, topic_id, &key("Duplicate objective")).await?;
    assert_eq!(rows_for_objective, 1);
    let duplicate = chapter_row(&app, topic_id, &key("Duplicate objective")).await?;
    assert_eq!(stored_lesson(&duplicate).solution, "FIRST_MANUAL_BODY");

    no_key_app
        .post(&chapters_url)
        .acting_as(&admin)
        .json(json!({ "kind": "lesson", "objective": "Missing key objective" }))
        .await
        .assert_status(503);
    let failed = chapter_row(&app, topic_id, &key("Missing key objective")).await?;
    assert_eq!(failed.state, "failed");
    assert_eq!(failed.attempt, 1);
    assert!(failed.content.is_none() && failed.model.is_none() && failed.generated_at.is_none());
    app.post(lessons_url)
        .acting_as(&admin)
        .json(manual_payload("Missing key objective", "MANUAL_TAKEOVER_BODY"))
        .await
        .assert_redirect();
    let recovered = chapter_row(&app, topic_id, &key("Missing key objective")).await?;
    assert_eq!(recovered.id, failed.id);
    assert_eq!(recovered.state, "ready");
    assert_eq!(recovered.attempt, 2);
    assert_eq!(recovered.authorship, "manual");
    assert_eq!(recovered.objective, "Missing key objective");
    assert!(recovered.model.is_none() && recovered.generated_at.is_none());
    assert!(recovered.started_at.is_none());
    assert_eq!(recovered.revision, failed.revision + 1);
    assert_eq!(stored_lesson(&recovered).solution, "MANUAL_TAKEOVER_BODY");
    assert_eq!(objective_rows(&app, topic_id, &key("Missing key objective")).await?, 1);
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    let late_success_request = retry_app
        .post(&chapters_url)
        .acting_as(&admin)
        .json(json!({ "kind": "lesson", "objective": "Late success objective" }));
    let late_success_task = tokio::spawn(async move { late_success_request.await });
    tokio::task::spawn_blocking(move || arrived0.recv_timeout(Duration::from_secs(10)))
        .await
        .unwrap()
        .expect("late success request reached provider");
    let pending = chapter_row(&app, topic_id, &key("Late success objective")).await?;
    assert_eq!(pending.state, "pending");
    assert_eq!(pending.attempt, 1);
    let initial_revision = pending.revision;
    app.post(lessons_url)
        .acting_as(&admin)
        .json(manual_payload("Late success objective", "LIVE_BLOCKED_MANUAL"))
        .await
        .assert_status(422)
        .assert_invalid(&["objective"]);
    assert_eq!(
        chapter_row(&app, topic_id, &key("Late success objective")).await?,
        pending
    );
    app.travel(239.seconds());
    app.post(lessons_url)
        .acting_as(&admin)
        .json(manual_payload("Late success objective", "BOUNDARY_BLOCKED_MANUAL"))
        .await
        .assert_status(422)
        .assert_invalid(&["objective"]);
    assert_eq!(
        chapter_row(&app, topic_id, &key("Late success objective")).await?,
        pending
    );
    app.travel(1.seconds());
    app.post(lessons_url)
        .acting_as(&admin)
        .json(manual_payload("Late success objective", "MANUAL_WINNER_BODY"))
        .await
        .assert_redirect();
    let winner = chapter_row(&app, topic_id, &key("Late success objective")).await?;
    assert_eq!(winner.id, pending.id);
    assert_eq!(winner.state, "ready");
    assert_eq!(winner.attempt, 2);
    assert_eq!(winner.authorship, "manual");
    assert_eq!(winner.revision, initial_revision + 1);
    assert!(winner.model.is_none() && winner.generated_at.is_none());
    assert!(winner.started_at.is_none());
    release0.send(()).unwrap();
    let late_success_response = late_success_task.await.unwrap();
    assert_eq!(
        late_success_response.status().as_u16(),
        502,
        "{}",
        late_success_response.text()
    );
    let after_late_completion = chapter_row(&app, topic_id, &key("Late success objective")).await?;
    assert_eq!(after_late_completion, winner);
    let rows_for_objective = objective_rows(&app, topic_id, &key("Late success objective")).await?;
    assert_eq!(rows_for_objective, 1);

    let late_failure_request = retry_app
        .post(&chapters_url)
        .acting_as(&admin)
        .json(json!({ "kind": "lesson", "objective": "Late failure objective" }));
    let late_failure_task = tokio::spawn(async move { late_failure_request.await });
    tokio::task::spawn_blocking(move || arrived1.recv_timeout(Duration::from_secs(10)))
        .await
        .unwrap()
        .expect("late failure request reached provider");
    let pending = chapter_row(&app, topic_id, &key("Late failure objective")).await?;
    assert_eq!(pending.state, "pending");
    assert_eq!(pending.attempt, 1);
    app.post(lessons_url)
        .acting_as(&admin)
        .json(manual_payload("Late failure objective", "MANUAL_FAILURE_WINNER_BODY"))
        .await
        .assert_redirect();
    let failure_winner = chapter_row(&app, topic_id, &key("Late failure objective")).await?;
    assert_eq!(failure_winner.id, pending.id);
    assert_eq!(failure_winner.state, "ready");
    assert_eq!(failure_winner.attempt, 2);
    assert_eq!(failure_winner.authorship, "manual");
    assert!(failure_winner.model.is_none() && failure_winner.generated_at.is_none());
    release1.send(()).unwrap();
    let late_failure_response = late_failure_task.await.unwrap();
    assert_eq!(
        late_failure_response.status().as_u16(),
        502,
        "{}",
        late_failure_response.text()
    );
    assert_eq!(
        chapter_row(&app, topic_id, &key("Late failure objective")).await?,
        failure_winner
    );
    assert_eq!(objective_rows(&app, topic_id, &key("Late failure objective")).await?, 1);
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    let archived_success_request = retry_app
        .post(&chapters_url)
        .acting_as(&admin)
        .json(json!({ "kind": "lesson", "objective": "Archived late success" }));
    let archived_success_task = tokio::spawn(async move { archived_success_request.await });
    tokio::task::spawn_blocking(move || arrived2.recv_timeout(Duration::from_secs(10)))
        .await
        .unwrap()
        .expect("archived late success request reached provider");
    let pending = chapter_row(&app, topic_id, &key("Archived late success")).await?;
    assert_eq!(pending.state, "pending");
    app.scope(async move || -> laravel::Result<()> {
        db::table("knowledge_chapters")
            .filter(db::col("id").eq(pending.id))
            .update(db::values! { archived_at: Some(laravel::now()) })
            .await?;
        Ok(())
    })
    .await?;
    let archived_pending = chapter_row(&app, topic_id, &key("Archived late success")).await?;
    release2.send(()).unwrap();
    let archived_success_response = archived_success_task.await.unwrap();
    assert_eq!(
        archived_success_response.status().as_u16(),
        409,
        "{}",
        archived_success_response.text()
    );
    assert_eq!(
        chapter_row(&app, topic_id, &key("Archived late success")).await?,
        archived_pending
    );
    assert!(archived_pending.archived_at.is_some());
    assert!(archived_pending.content.is_none() && archived_pending.model.is_none());
    assert!(archived_pending.generated_at.is_none());

    let archived_failure_request = retry_app
        .post(&chapters_url)
        .acting_as(&admin)
        .json(json!({ "kind": "lesson", "objective": "Archived late failure" }));
    let archived_failure_task = tokio::spawn(async move { archived_failure_request.await });
    tokio::task::spawn_blocking(move || arrived3.recv_timeout(Duration::from_secs(10)))
        .await
        .unwrap()
        .expect("archived late failure request reached provider");
    let pending = chapter_row(&app, topic_id, &key("Archived late failure")).await?;
    assert_eq!(pending.state, "pending");
    app.scope(async move || -> laravel::Result<()> {
        db::table("knowledge_chapters")
            .filter(db::col("id").eq(pending.id))
            .update(db::values! { archived_at: Some(laravel::now()) })
            .await?;
        Ok(())
    })
    .await?;
    let archived_pending = chapter_row(&app, topic_id, &key("Archived late failure")).await?;
    release3.send(()).unwrap();
    let archived_failure_response = archived_failure_task.await.unwrap();
    assert_eq!(
        archived_failure_response.status().as_u16(),
        502,
        "{}",
        archived_failure_response.text()
    );
    assert_eq!(
        chapter_row(&app, topic_id, &key("Archived late failure")).await?,
        archived_pending
    );
    assert!(archived_pending.archived_at.is_some());

    app.post(lessons_url)
        .acting_as(&admin)
        .json(manual_payload("Same second objective", "SAME_SECOND_INITIAL"))
        .await
        .assert_redirect();
    let initial = chapter_row(&app, topic_id, &key("Same second objective")).await?;
    let initial_revision = initial.revision;
    app.freeze_time();
    let lesson_url = format!("/admin/knowledge-vault/lessons/{}", initial.id);
    let edit_input =
        |solution: &str| lesson_content_json("Explain.", vec![lesson_example("Example.", None)], "Try.", solution);
    let first_edit = app.patch(&lesson_url).acting_as(&admin).json(lesson_body(
        topic_id,
        "Same second title A",
        Some("Same second objective"),
        Some(initial.revision),
        edit_input("SAME_SECOND_INITIAL"),
    ));
    let second_edit = app.patch(&lesson_url).acting_as(&admin).json(lesson_body(
        topic_id,
        "Same second title B",
        Some("Same second objective"),
        Some(initial.revision),
        edit_input("SAME_SECOND_INITIAL"),
    ));
    let (first_response, second_response) = tokio::join!(first_edit, second_edit);
    let mut redirects = 0;
    let mut conflicts = 0;
    for response in [&first_response, &second_response] {
        if response.status().is_redirection() {
            redirects += 1;
        } else {
            response.assert_status(422).assert_invalid(&["revision"]);
            conflicts += 1;
        }
    }
    assert_eq!((redirects, conflicts), (1, 1));
    let edit_winner = chapter_row(&app, topic_id, &key("Same second objective")).await?;
    assert_eq!(edit_winner.revision, initial_revision + 1);
    assert_eq!(edit_winner.authorship, "manual");
    assert!(
        matches!(
            edit_winner.title.as_deref(),
            Some("Same second title A") | Some("Same second title B")
        ),
        "unexpected winner title {:?}",
        edit_winner.title
    );

    app.post(lessons_url)
        .acting_as(&admin)
        .json(manual_payload("Archived prompt objective", "PROMPT_BODY_CANARY"))
        .await
        .assert_redirect();
    let archived_prompt = chapter_row(&app, topic_id, &key("Archived prompt objective")).await?;
    app.post(format!(
        "/admin/knowledge-vault/archives/chapter/{}",
        archived_prompt.id
    ))
    .acting_as(&admin)
    .json(json!({ "revision": archived_prompt.revision }))
    .await
    .assert_redirect();
    let generated = retry_app
        .post(&chapters_url)
        .acting_as(&admin)
        .json(json!({ "kind": "lesson", "objective": "Prompt check objective" }))
        .await;
    assert_eq!(generated.status().as_u16(), 200, "{}", generated.text());
    let captured: Vec<CapturedRequest> = requests.try_iter().collect();
    assert_eq!(captured.len(), 5);
    let prompt_request = captured.last().expect("prompt request");
    let prompt_data = chapter_prompt_data(&prompt_request.body);
    let titles: Vec<&str> = prompt_data["titles"]
        .as_array()
        .expect("prompt titles")
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    assert!(
        !titles.contains(&"Archived prompt title") && !titles.contains(&"Archived prompt objective"),
        "archived objective leaked into prompt titles: {titles:?}"
    );
    let display_title = edit_winner.title.as_deref().expect("edited title");
    assert!(
        titles.contains(&display_title),
        "renamed title missing from prompt titles: {titles:?}"
    );
    let prompt_text = prompt_request.body.to_string();
    assert!(!prompt_text.contains("PROMPT_BODY_CANARY"));
    assert!(!prompt_text.contains("LATE_SUCCESS_BODY"));
    assert!(!prompt_text.contains("MANUAL_WINNER_BODY"));
    assert_eq!(calls.load(Ordering::SeqCst), 5);

    app.post(lessons_url)
        .acting_as(&admin)
        .json(manual_payload("Protected manual objective", "PROTECTED_MANUAL_BODY"))
        .await
        .assert_redirect();
    let protected_manual = chapter_row(&app, topic_id, &key("Protected manual objective")).await?;
    let corrupt_manual = "not json MANUAL_CORRUPT".to_string();
    let manual_id = protected_manual.id;
    app.scope(async move || -> laravel::Result<()> {
        db::query!("UPDATE knowledge_chapters SET content = {corrupt_manual} WHERE id = {manual_id}")
            .update()
            .await?;
        Ok(())
    })
    .await?;
    let corrupted_manual = chapter_row(&app, topic_id, &key("Protected manual objective")).await?;
    assert_eq!(corrupted_manual.content.as_deref(), Some("not json MANUAL_CORRUPT"));
    let generation = app
        .post(&chapters_url)
        .acting_as(&admin)
        .json(json!({ "kind": "lesson", "objective": "Protected manual objective" }))
        .await;
    assert_eq!(generation.status().as_u16(), 200, "{}", generation.text());
    assert_eq!(generation.json()["id"].as_i64(), Some(protected_manual.id));
    assert_eq!(
        chapter_row(&app, topic_id, &key("Protected manual objective")).await?,
        corrupted_manual
    );
    assert_eq!(calls.load(Ordering::SeqCst), 5);

    let protected_edited = app
        .scope(async || ready_lesson(topic_id, "Protected edited objective", "EDIT_BODY").await)
        .await?;
    let protected_edited_row = chapter_row(&app, topic_id, &key("Protected edited objective")).await?;
    app.patch(format!("/admin/knowledge-vault/lessons/{}", protected_edited.id))
        .acting_as(&admin)
        .json(lesson_body(
            topic_id,
            "Protected edited title",
            Some("Protected edited objective"),
            Some(protected_edited_row.revision),
            lesson_content_json(
                "Explain the objective.",
                vec![lesson_example("Worked example.", None)],
                "Practice.",
                "EDIT_BODY",
            ),
        ))
        .await
        .assert_redirect();
    let edited_ready = chapter_row(&app, topic_id, &key("Protected edited objective")).await?;
    assert_eq!(edited_ready.authorship, "edited_generated");
    assert!(edited_ready.edited_at.is_some());
    let corrupt_edited = "not json EDITED_CORRUPT".to_string();
    let edited_id = edited_ready.id;
    app.scope(async move || -> laravel::Result<()> {
        db::query!("UPDATE knowledge_chapters SET content = {corrupt_edited} WHERE id = {edited_id}")
            .update()
            .await?;
        Ok(())
    })
    .await?;
    let corrupted_edited = chapter_row(&app, topic_id, &key("Protected edited objective")).await?;
    assert_eq!(corrupted_edited.content.as_deref(), Some("not json EDITED_CORRUPT"));
    let generation = app
        .post(&chapters_url)
        .acting_as(&admin)
        .json(json!({ "kind": "lesson", "objective": "Protected edited objective" }))
        .await;
    assert_eq!(generation.status().as_u16(), 200, "{}", generation.text());
    assert_eq!(generation.json()["id"].as_i64(), Some(edited_ready.id));
    assert_eq!(
        chapter_row(&app, topic_id, &key("Protected edited objective")).await?,
        corrupted_edited
    );
    assert_eq!(calls.load(Ordering::SeqCst), 5);
    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_management_lesson_move(_app: Application) -> laravel::Result<()> {
    use laravel::time::{Dates, ToSpan};

    let (base, _requests, calls) = counted_chapter_server(|_, _| (500, "application/json", "{}".to_string()));
    let (_database, app) = chapter_setup(&base).await?;
    let (admin, source_id, dest_id, go_id) = app
        .scope(async || -> laravel::Result<(User, i64, i64, i64)> {
            let admin = User::factory().admin().create().await?;
            let catalog = Catalog::load().await?;
            Ok((
                admin,
                catalog.lookup("Rust").unwrap().id,
                catalog.lookup("PostgreSQL").unwrap().id,
                catalog.lookup("Go").unwrap().id,
            ))
        })
        .await?;
    let original = app
        .scope(async || -> laravel::Result<KnowledgeChapter> {
            create!(KnowledgeChapter {
                topic_id: source_id,
                kind: ChapterKind::Outline,
                objective: "",
                objective_key: "",
                state: ChapterState::Ready,
                attempt: 1,
                started_at: None,
                content: Some(db::Json(archive_outline_content(&["Borrow shared data"]))),
                model: Some("test-model".to_string()),
                generated_at: Some(laravel::now()),
                title: None::<String>,
                edited_at: None,
                archived_at: None,
            })
            .await?;
            create!(KnowledgeChapter {
                topic_id: dest_id,
                kind: ChapterKind::Outline,
                objective: "",
                objective_key: "",
                state: ChapterState::Ready,
                attempt: 1,
                started_at: None,
                content: Some(db::Json(archive_outline_content(&[
                    "Borrow shared data",
                    "Other objective"
                ]))),
                model: Some("test-model".to_string()),
                generated_at: Some(laravel::now()),
                title: None::<String>,
                edited_at: None,
                archived_at: None,
            })
            .await?;
            ready_lesson(source_id, "Borrow shared data", "ORIGINAL_BODY_CANARY").await
        })
        .await?;
    let original_row = chapter_row(&app, source_id, &key("Borrow shared data")).await?;
    let input_lesson = lesson_content_json(
        "Explain the objective.",
        vec![lesson_example("Worked example.", None)],
        "Practice.",
        "ORIGINAL_BODY_CANARY",
    );
    let move_url = format!("/admin/knowledge-vault/lessons/{}", original.id);
    let moved_response = app
        .patch(&move_url)
        .acting_as(&admin)
        .json(lesson_body(
            dest_id,
            "Borrow shared data",
            Some("Borrow shared data"),
            Some(original_row.revision),
            input_lesson.clone(),
        ))
        .await;
    moved_response.assert_redirect();
    moved_response.assert_redirect_to(format!(
        "/admin/knowledge-vault/topics/{dest_id}?chapter={}#handbook-chapter-heading",
        original.id
    ));
    let moved = chapter_row(&app, dest_id, &key("Borrow shared data")).await?;
    assert_eq!(moved.id, original.id);
    assert_eq!(moved.content, original_row.content);
    assert_eq!(moved.authorship, "generated");
    assert!(moved.edited_at.is_none());
    assert_eq!(moved.model, original_row.model);
    assert_eq!(moved.generated_at, original_row.generated_at);
    assert_eq!(moved.objective, "Borrow shared data");
    assert_eq!(moved.revision, original_row.revision + 1);
    assert_eq!(moved.created_at, original_row.created_at);
    assert_eq!(moved.title.as_deref(), Some("Borrow shared data"));
    assert!(
        chapter_rows(&app, source_id)
            .await?
            .iter()
            .all(|row| row.id != original.id)
    );

    let source_page = app
        .get(format!("/admin/knowledge-vault/topics/{source_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    source_page.equals("outline.objectives.0.chapter_id", serde_json::Value::Null);
    let dest_page = app
        .get(format!("/admin/knowledge-vault/topics/{dest_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    dest_page
        .equals("outline.objectives.0.chapter_id", moved.id)
        .equals("outline.objectives.1.chapter_id", serde_json::Value::Null);

    app.post("/admin/knowledge-vault/lessons")
        .acting_as(&admin)
        .json(lesson_body(
            source_id,
            "Borrow shared data",
            Some("Borrow shared data"),
            None,
            lesson_content_json(
                "Replacement explanation.",
                vec![lesson_example("Replacement example.", Some("    let x = 1;\n"))],
                "Replacement practice.",
                "REPLACEMENT_BODY",
            ),
        ))
        .await
        .assert_redirect();
    let replacement = chapter_row(&app, source_id, &key("Borrow shared data")).await?;
    assert_ne!(replacement.id, original.id);
    assert_eq!(replacement.authorship, "manual");
    let source_page_after = app
        .get(format!("/admin/knowledge-vault/topics/{source_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    source_page_after.equals("outline.objectives.0.chapter_id", replacement.id);

    app.patch(&move_url)
        .acting_as(&admin)
        .json(lesson_body(
            dest_id,
            "Borrow shared data",
            Some("Borrow shared data"),
            Some(moved.revision),
            input_lesson.clone(),
        ))
        .await
        .assert_redirect();
    let unchanged = chapter_row(&app, dest_id, &key("Borrow shared data")).await?;
    assert_eq!(unchanged.authorship, "generated");
    assert!(unchanged.edited_at.is_none());
    assert_eq!(unchanged.content, original_row.content);
    assert_eq!(unchanged.revision, moved.revision + 1);

    app.patch(&move_url)
        .acting_as(&admin)
        .json(lesson_body(
            dest_id,
            "Lifetimes in practice",
            Some("Borrow shared data"),
            Some(unchanged.revision),
            lesson_content_json(
                "Updated explanation.",
                vec![lesson_example("Updated example.", Some("let y = 2;\n"))],
                "Updated practice.",
                "UPDATED_BODY_CANARY",
            ),
        ))
        .await
        .assert_redirect();
    let edited = chapter_row(&app, dest_id, &key("Borrow shared data")).await?;
    assert_eq!(edited.id, original.id);
    assert_eq!(edited.authorship, "edited_generated");
    assert_eq!(edited.generated_at, original_row.generated_at);
    assert_eq!(edited.model, original_row.model);
    assert!(edited.edited_at.is_some());
    assert_eq!(edited.title.as_deref(), Some("Lifetimes in practice"));
    assert_eq!(edited.objective, "Borrow shared data");
    assert_eq!(edited.objective_key, key("Borrow shared data"));
    assert_eq!(edited.revision, unchanged.revision + 1);
    assert_eq!(edited.created_at, original_row.created_at);
    assert_eq!(stored_lesson(&edited).solution, "UPDATED_BODY_CANARY");
    let edited_page = app
        .get(format!("/admin/knowledge-vault/topics/{dest_id}?chapter={}", edited.id))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    edited_page.equals("outline.objectives.0.chapter_id", edited.id);
    assert_eq!(
        chapter_row(&app, source_id, &key("Borrow shared data")).await?.id,
        replacement.id
    );

    let title_only = app
        .scope(async || ready_lesson(dest_id, "Title only generated", "TITLE_ONLY_BODY").await)
        .await?;
    let title_only_row = chapter_row(&app, dest_id, &key("Title only generated")).await?;
    app.patch(format!("/admin/knowledge-vault/lessons/{}", title_only.id))
        .acting_as(&admin)
        .json(lesson_body(
            dest_id,
            "Renamed generated lesson",
            Some("Title only generated"),
            Some(title_only_row.revision),
            lesson_content_json(
                "Explain the objective.",
                vec![lesson_example("Worked example.", None)],
                "Practice.",
                "TITLE_ONLY_BODY",
            ),
        ))
        .await
        .assert_redirect();
    let renamed_generated = chapter_row(&app, dest_id, &key("Title only generated")).await?;
    assert_eq!(renamed_generated.authorship, "edited_generated");
    assert!(renamed_generated.edited_at.is_some());
    assert_eq!(renamed_generated.content, title_only_row.content);
    assert_eq!(renamed_generated.title.as_deref(), Some("Renamed generated lesson"));

    let standalone = app
        .scope(async || ready_lesson(dest_id, "Standalone move objective", "STANDALONE_BODY").await)
        .await?;
    let standalone_row = chapter_row(&app, dest_id, &key("Standalone move objective")).await?;
    app.patch(format!("/admin/knowledge-vault/lessons/{}", standalone.id))
        .acting_as(&admin)
        .json(lesson_body(
            go_id,
            "Standalone move objective",
            Some("Standalone move objective"),
            Some(standalone_row.revision),
            lesson_content_json(
                "Explain the objective.",
                vec![lesson_example("Worked example.", None)],
                "Practice.",
                "STANDALONE_BODY",
            ),
        ))
        .await
        .assert_redirect();
    let standalone_moved = chapter_row(&app, go_id, &key("Standalone move objective")).await?;
    assert_eq!(standalone_moved.id, standalone.id);
    assert_eq!(standalone_moved.content, standalone_row.content);
    assert_eq!(standalone_moved.authorship, "generated");
    let go_page = app
        .get(format!("/admin/knowledge-vault/topics/{go_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    assert!(go_page.page().props["outline"].is_null());
    let go_chapters = go_page.page().props["chapters"].as_array().expect("chapters");
    assert!(go_chapters.iter().any(|chapter| {
        chapter["id"] == json!(standalone.id)
            && chapter["objective"] == json!("Standalone move objective")
            && chapter["state"] == json!("ready")
    }));

    let conflicting_content = |solution: &str| {
        lesson_content_json(
            "Explain the objective.",
            vec![lesson_example("Worked example.", None)],
            "Practice.",
            solution,
        )
    };

    let (ready_source, ready_dest) = app
        .scope(async || -> laravel::Result<(KnowledgeChapter, KnowledgeChapter)> {
            Ok((
                ready_lesson(source_id, "Ready conflict objective", "READY_SOURCE_BODY").await?,
                ready_lesson(dest_id, "Ready conflict objective", "READY_DEST_BODY").await?,
            ))
        })
        .await?;
    let ready_source_before = chapter_row(&app, source_id, &key("Ready conflict objective")).await?;
    let ready_dest_before = chapter_row(&app, dest_id, &key("Ready conflict objective")).await?;
    app.patch(format!("/admin/knowledge-vault/lessons/{}", ready_source.id))
        .acting_as(&admin)
        .json(lesson_body(
            dest_id,
            "Ready conflict objective",
            Some("Ready conflict objective"),
            Some(ready_source_before.revision),
            conflicting_content("READY_SOURCE_BODY"),
        ))
        .await
        .assert_status(422)
        .assert_invalid(&["objective"]);
    assert_eq!(
        chapter_row(&app, source_id, &key("Ready conflict objective")).await?,
        ready_source_before
    );
    assert_eq!(
        chapter_row(&app, dest_id, &key("Ready conflict objective")).await?,
        ready_dest_before
    );
    assert_eq!(ready_dest.id, ready_dest_before.id);

    let archived_source = app
        .scope(async || ready_lesson(source_id, "Archived conflict objective", "ARCHIVED_SOURCE_BODY").await)
        .await?;
    app.scope(async || -> laravel::Result<()> {
        let mut archived = ready_lesson(dest_id, "Archived conflict objective", "ARCHIVED_DEST_BODY").await?;
        update!(archived {
            archived_at: Some(laravel::now()),
        })
        .await?;
        Ok(())
    })
    .await?;
    let archived_source_before = chapter_row(&app, source_id, &key("Archived conflict objective")).await?;
    let archived_dest_before = chapter_row(&app, dest_id, &key("Archived conflict objective")).await?;
    assert!(archived_dest_before.archived_at.is_some());
    app.patch(format!("/admin/knowledge-vault/lessons/{}", archived_source.id))
        .acting_as(&admin)
        .json(lesson_body(
            dest_id,
            "Archived conflict objective",
            Some("Archived conflict objective"),
            Some(archived_source_before.revision),
            conflicting_content("ARCHIVED_SOURCE_BODY"),
        ))
        .await
        .assert_status(422)
        .assert_invalid(&["objective"]);
    assert_eq!(
        chapter_row(&app, source_id, &key("Archived conflict objective")).await?,
        archived_source_before
    );
    assert_eq!(
        chapter_row(&app, dest_id, &key("Archived conflict objective")).await?,
        archived_dest_before
    );

    let live_source = app
        .scope(async || ready_lesson(source_id, "Live conflict objective", "LIVE_SOURCE_BODY").await)
        .await?;
    app.scope(async || -> laravel::Result<()> {
        create!(KnowledgeChapter {
            topic_id: dest_id,
            kind: ChapterKind::Lesson,
            objective: "Live conflict objective",
            objective_key: key("Live conflict objective"),
            state: ChapterState::Pending,
            attempt: 1,
            started_at: Some(laravel::now()),
            content: None,
            model: None,
            generated_at: None,
            title: Some("Live conflict objective".to_string()),
            edited_at: None,
            archived_at: None,
        })
        .await?;
        Ok(())
    })
    .await?;
    let live_source_before = chapter_row(&app, source_id, &key("Live conflict objective")).await?;
    let live_dest_before = chapter_row(&app, dest_id, &key("Live conflict objective")).await?;
    app.patch(format!("/admin/knowledge-vault/lessons/{}", live_source.id))
        .acting_as(&admin)
        .json(lesson_body(
            dest_id,
            "Live conflict objective",
            Some("Live conflict objective"),
            Some(live_source_before.revision),
            conflicting_content("LIVE_SOURCE_BODY"),
        ))
        .await
        .assert_status(422)
        .assert_invalid(&["objective"]);
    assert_eq!(
        chapter_row(&app, source_id, &key("Live conflict objective")).await?,
        live_source_before
    );
    assert_eq!(
        chapter_row(&app, dest_id, &key("Live conflict objective")).await?,
        live_dest_before
    );

    let failed_source = app
        .scope(async || ready_lesson(source_id, "Failed conflict objective", "FAILED_SOURCE_BODY").await)
        .await?;
    let failed_dest = app
        .scope(async || -> laravel::Result<KnowledgeChapter> {
            create!(KnowledgeChapter {
                topic_id: dest_id,
                kind: ChapterKind::Lesson,
                objective: "Failed conflict objective",
                objective_key: key("Failed conflict objective"),
                state: ChapterState::Failed,
                attempt: 2,
                started_at: Some(laravel::now()),
                content: None,
                model: None,
                generated_at: None,
                title: Some("Failed conflict objective".to_string()),
                edited_at: None,
                archived_at: None,
            })
            .await
        })
        .await?;
    let failed_source_before = chapter_row(&app, source_id, &key("Failed conflict objective")).await?;
    app.patch(format!("/admin/knowledge-vault/lessons/{}", failed_source.id))
        .acting_as(&admin)
        .json(lesson_body(
            dest_id,
            "Failed conflict objective",
            Some("Failed conflict objective"),
            Some(failed_source_before.revision),
            conflicting_content("FAILED_SOURCE_BODY"),
        ))
        .await
        .assert_redirect();
    let moved_failed = chapter_row(&app, dest_id, &key("Failed conflict objective")).await?;
    assert_eq!(moved_failed.id, failed_source.id);
    assert_eq!(moved_failed.content, failed_source_before.content);
    assert_eq!(moved_failed.authorship, "generated");
    assert_eq!(moved_failed.model, failed_source_before.model);
    assert_eq!(moved_failed.generated_at, failed_source_before.generated_at);
    assert_eq!(moved_failed.revision, failed_source_before.revision + 1);
    assert_ne!(moved_failed.id, failed_dest.id);
    assert!(
        chapter_rows(&app, source_id)
            .await?
            .iter()
            .all(|row| row.id != failed_source_before.id)
    );
    assert_eq!(
        chapter_rows(&app, dest_id)
            .await?
            .iter()
            .filter(|row| row.objective_key == key("Failed conflict objective"))
            .count(),
        1
    );

    let expired_started_at = laravel::now().minus(300.seconds()).timestamp();
    let expired_source = app
        .scope(async || ready_lesson(source_id, "Expired conflict objective", "EXPIRED_SOURCE_BODY").await)
        .await?;
    let expired_dest = app
        .scope(async move || -> laravel::Result<KnowledgeChapter> {
            create!(KnowledgeChapter {
                topic_id: dest_id,
                kind: ChapterKind::Lesson,
                objective: "Expired conflict objective",
                objective_key: key("Expired conflict objective"),
                state: ChapterState::Pending,
                attempt: 4,
                started_at: Some(expired_started_at),
                content: None,
                model: None,
                generated_at: None,
                title: Some("Expired conflict objective".to_string()),
                edited_at: None,
                archived_at: None,
            })
            .await
        })
        .await?;
    let expired_source_before = chapter_row(&app, source_id, &key("Expired conflict objective")).await?;
    app.patch(format!("/admin/knowledge-vault/lessons/{}", expired_source.id))
        .acting_as(&admin)
        .json(lesson_body(
            dest_id,
            "Expired conflict objective",
            Some("Expired conflict objective"),
            Some(expired_source_before.revision),
            conflicting_content("EXPIRED_SOURCE_BODY"),
        ))
        .await
        .assert_redirect();
    let moved_expired = chapter_row(&app, dest_id, &key("Expired conflict objective")).await?;
    assert_eq!(moved_expired.id, expired_source.id);
    assert_eq!(moved_expired.content, expired_source_before.content);
    assert_eq!(moved_expired.authorship, "generated");
    assert_ne!(moved_expired.id, expired_dest.id);
    assert!(
        chapter_rows(&app, dest_id)
            .await?
            .iter()
            .all(|row| row.id != expired_dest.id)
    );

    let forced_source = app
        .scope(async || ready_lesson(source_id, "Forced failure objective", "FORCED_SOURCE_BODY").await)
        .await?;
    let forced_dest = app
        .scope(async move || -> laravel::Result<KnowledgeChapter> {
            create!(KnowledgeChapter {
                topic_id: dest_id,
                kind: ChapterKind::Lesson,
                objective: "Forced failure objective",
                objective_key: key("Forced failure objective"),
                state: ChapterState::Pending,
                attempt: 3,
                started_at: Some(expired_started_at),
                content: None,
                model: None,
                generated_at: None,
                title: Some("Forced failure objective".to_string()),
                edited_at: None,
                archived_at: None,
            })
            .await
        })
        .await?;
    let forced_source_before = chapter_row(&app, source_id, &key("Forced failure objective")).await?;
    let forced_dest_before = chapter_row(&app, dest_id, &key("Forced failure objective")).await?;
    app.scope(async || -> laravel::Result<()> {
        db::query!(
            "CREATE TRIGGER force_lesson_move_failure BEFORE UPDATE OF topic_id ON knowledge_chapters BEGIN SELECT RAISE(ABORT, 'forced move failure'); END"
        )
        .statement()
        .await?;
        Ok(())
    })
    .await?;
    app.patch(format!("/admin/knowledge-vault/lessons/{}", forced_source.id))
        .acting_as(&admin)
        .json(lesson_body(
            dest_id,
            "Forced failure objective",
            Some("Forced failure objective"),
            Some(forced_source_before.revision),
            conflicting_content("FORCED_SOURCE_BODY"),
        ))
        .await
        .assert_server_error();
    app.scope(async || -> laravel::Result<()> {
        db::query!("DROP TRIGGER force_lesson_move_failure").statement().await?;
        Ok(())
    })
    .await?;
    assert_eq!(
        chapter_row(&app, source_id, &key("Forced failure objective")).await?,
        forced_source_before
    );
    assert_eq!(
        chapter_row(&app, dest_id, &key("Forced failure objective")).await?,
        forced_dest_before
    );
    assert_eq!(forced_source.id, forced_source_before.id);
    assert_eq!(forced_dest.id, forced_dest_before.id);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_management_lesson_views(_app: Application) -> laravel::Result<()> {
    let (base, _requests, calls) = counted_chapter_server(|_call, body| {
        if chapter_is_outline(body) {
            (
                200,
                "application/json",
                chapter_chat_body(&chapter_outline_json(&["Generated objective"])),
            )
        } else {
            (
                200,
                "application/json",
                chapter_chat_body(&chapter_lesson_json("GENERATED_SELECTED_BODY")),
            )
        }
    });
    let (database, setup_app) = chapter_setup(&base).await?;
    let app = database.app(Some(&base));
    let no_ai = database.app(None);
    let (admin, rust_id, postgres_id) = setup_app
        .scope(async || -> laravel::Result<(User, i64, i64)> {
            let admin = User::factory().admin().create().await?;
            let catalog = Catalog::load().await?;
            Ok((
                admin,
                catalog.lookup("Rust").unwrap().id,
                catalog.lookup("PostgreSQL").unwrap().id,
            ))
        })
        .await?;

    let outline = setup_app
        .scope(async || -> laravel::Result<KnowledgeChapter> {
            create!(KnowledgeChapter {
                topic_id: rust_id,
                kind: ChapterKind::Outline,
                objective: "",
                objective_key: "",
                state: ChapterState::Ready,
                attempt: 1,
                started_at: None,
                content: Some(db::Json(archive_outline_content(&[
                    "Vector embeddings",
                    "Generated objective",
                ]))),
                model: Some("outline-test".to_string()),
                generated_at: Some(laravel::now()),
                title: None::<String>,
                edited_at: None,
                archived_at: None,
            })
            .await
        })
        .await?;

    let lessons_url = "/admin/knowledge-vault/lessons";
    let manual_content = lesson_content_json(
        "Explain vector embeddings.",
        vec![lesson_example("Embed a vector.", Some("    return x\n"))],
        "Try embedding a word.",
        "MANUAL_SELECTED_BODY",
    );
    no_ai
        .post(lessons_url)
        .acting_as(&admin)
        .json(lesson_body(
            rust_id,
            "Vector embeddings",
            None,
            None,
            manual_content.clone(),
        ))
        .await
        .assert_redirect();
    let manual_created = chapter_row(&setup_app, rust_id, &key("Vector embeddings")).await?;
    no_ai
        .patch(format!("/admin/knowledge-vault/lessons/{}", manual_created.id))
        .acting_as(&admin)
        .json(lesson_body(
            rust_id,
            "Vector spaces",
            Some("Vector embeddings"),
            Some(manual_created.revision),
            manual_content,
        ))
        .await
        .assert_redirect();
    let manual = chapter_row(&setup_app, rust_id, &key("Vector embeddings")).await?;
    assert_eq!(manual.title.as_deref(), Some("Vector spaces"));
    assert_eq!(manual.authorship, "manual");

    no_ai
        .post(lessons_url)
        .acting_as(&admin)
        .json(lesson_body(
            rust_id,
            "Unselected lesson",
            Some("Unselected objective"),
            None,
            lesson_content_json(
                "Unselected explanation.",
                vec![lesson_example("Unselected example.", None)],
                "Unselected exercise.",
                "UNSELECTED_BODY_CANARY",
            ),
        ))
        .await
        .assert_redirect();
    let unselected = chapter_row(&setup_app, rust_id, &key("Unselected objective")).await?;

    let generated_response = app
        .post(format!("/admin/knowledge-vault/topics/{rust_id}/chapters"))
        .acting_as(&admin)
        .json(json!({ "kind": "lesson", "objective": "Generated objective" }))
        .await;
    assert_eq!(generated_response.status().as_u16(), 200);
    let generated = chapter_row(&setup_app, rust_id, &key("Generated objective")).await?;
    assert_eq!(generated.authorship, "generated");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let generated_page = no_ai
        .get(format!(
            "/admin/knowledge-vault/topics/{rust_id}?chapter={}",
            generated.id
        ))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    generated_page
        .equals("chapter.title", "Generated objective")
        .equals("chapter.objective", "Generated objective")
        .equals("chapter.authorship", "generated")
        .equals("chapter.model", "knowledge-test")
        .equals("chapter.edited_at", serde_json::Value::Null)
        .equals("chapter.revision", generated.revision);
    assert!(generated_page.page().props["chapter"]["generated_at"].is_string());
    let generated_serialized = serde_json::to_string(&generated_page.page().props)?;
    assert!(!generated_serialized.contains("UNSELECTED_BODY"));

    app.patch(format!("/admin/knowledge-vault/lessons/{}", generated.id))
        .acting_as(&admin)
        .json(lesson_body(
            rust_id,
            "Generated renamed",
            Some("Generated objective"),
            Some(generated.revision),
            lesson_content_json(
                "Edited explanation.",
                vec![lesson_example("Edited example.", None)],
                "Edited exercise.",
                "EDITED_GENERATED_BODY",
            ),
        ))
        .await
        .assert_redirect();
    let edited = chapter_row(&setup_app, rust_id, &key("Generated objective")).await?;
    assert_eq!(edited.authorship, "edited_generated");
    assert_eq!(edited.model, generated.model);
    assert_eq!(edited.generated_at, generated.generated_at);
    assert!(edited.edited_at.is_some());

    let edited_page = no_ai
        .get(format!("/admin/knowledge-vault/topics/{rust_id}?chapter={}", edited.id))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    edited_page
        .equals("chapter.title", "Generated renamed")
        .equals("chapter.objective", "Generated objective")
        .equals("chapter.authorship", "edited_generated")
        .equals("chapter.model", "knowledge-test")
        .equals("chapter.revision", edited.revision);
    let edited_props = edited_page.page().props.clone();
    assert_eq!(
        edited_props["chapter"]["generated_at"],
        generated_page.page().props["chapter"]["generated_at"]
    );
    assert!(edited_props["chapter"]["edited_at"].is_string());
    assert_eq!(edited_props["outline"]["objectives"][1]["chapter_id"], json!(edited.id));

    let manual_page = no_ai
        .get(format!("/admin/knowledge-vault/topics/{rust_id}?chapter={}", manual.id))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    manual_page
        .equals("chapter.title", "Vector spaces")
        .equals("chapter.objective", "Vector embeddings")
        .equals("chapter.authorship", "manual")
        .equals("chapter.model", serde_json::Value::Null)
        .equals("chapter.generated_at", serde_json::Value::Null)
        .equals("chapter.edited_at", serde_json::Value::Null)
        .equals("chapter.revision", manual.revision)
        .equals("chapter.content.solution", "MANUAL_SELECTED_BODY")
        .equals("outline.objectives.0.chapter_id", manual.id)
        .equals("outline.objectives.1.chapter_id", edited.id)
        .equals("chapters.0.id", outline.id)
        .equals("chapters.0.kind", "outline")
        .equals("chapters.0.title", serde_json::Value::Null)
        .equals("chapters.0.revision", outline.revision)
        .equals("chapters.1.id", manual.id)
        .equals("chapters.1.kind", "lesson")
        .equals("chapters.1.objective", "Vector embeddings")
        .equals("chapters.1.title", "Vector spaces")
        .equals("chapters.1.state", "ready")
        .equals("chapters.1.revision", manual.revision)
        .equals("chapters.2.id", unselected.id)
        .equals("chapters.3.id", generated.id);
    let serialized_props = serde_json::to_string(&manual_page.page().props)?;
    assert!(serialized_props.contains("MANUAL_SELECTED_BODY"));
    assert!(!serialized_props.contains("UNSELECTED_BODY"));
    assert!(!serialized_props.contains("EDITED_GENERATED_BODY"));
    assert!(!serialized_props.contains("GENERATED_SELECTED_BODY"));
    for forbidden in ["\"attempt\"", "\"started_at\"", "\"objective_key\""] {
        assert!(!serialized_props.contains(forbidden), "{forbidden}");
    }

    no_ai
        .get(format!(
            "/admin/knowledge-vault/topics/{postgres_id}?chapter={}",
            manual.id
        ))
        .acting_as(&admin)
        .await
        .assert_status(404);
    no_ai
        .get(format!(
            "/admin/knowledge-vault/settings?section=chapters&topic_id={postgres_id}&chapter_id={}",
            manual.id
        ))
        .acting_as(&admin)
        .await
        .assert_status(404);

    let settings_list = no_ai
        .get("/admin/knowledge-vault/settings?section=chapters")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    settings_list.equals("section", "chapters");
    let rows = settings_list.page().props["chapters"].as_array().expect("chapter rows");
    let manual_row = rows
        .iter()
        .find(|row| row["id"] == json!(manual.id))
        .expect("manual chapter row");
    assert_eq!(manual_row["topic_id"], json!(rust_id));
    assert_eq!(manual_row["subject"], json!("Rust"));
    assert_eq!(manual_row["title"], json!("Vector spaces"));
    assert_eq!(manual_row["objective"], json!("Vector embeddings"));
    assert_eq!(manual_row["source"], json!("manual"));
    assert_eq!(manual_row["state"], json!("ready"));
    assert_eq!(manual_row["revision"], json!(manual.revision));
    let edited_row = rows
        .iter()
        .find(|row| row["id"] == json!(edited.id))
        .expect("edited chapter row");
    assert_eq!(edited_row["title"], json!("Generated renamed"));
    assert_eq!(edited_row["source"], json!("edited_generated"));
    assert_eq!(edited_row["state"], json!("ready"));
    assert_eq!(edited_row["revision"], json!(edited.revision));
    let settings_serialized = serde_json::to_string(&settings_list.page().props)?;
    assert!(!settings_serialized.contains("UNSELECTED_BODY"));
    assert!(!settings_serialized.contains("MANUAL_SELECTED_BODY"));
    assert!(!settings_serialized.contains("GENERATED_SELECTED_BODY"));
    assert!(!settings_serialized.contains("EDITED_GENERATED_BODY"));

    let title_search = no_ai
        .get("/admin/knowledge-vault/settings?section=chapters&q=Vector%20spaces")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let title_rows = title_search.page().props["chapters"]
        .as_array()
        .expect("title search rows");
    assert_eq!(title_rows.len(), 1);
    assert_eq!(title_rows[0]["id"], json!(manual.id));
    let subject_search = no_ai
        .get("/admin/knowledge-vault/settings?section=chapters&q=Rust")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let subject_rows = subject_search.page().props["chapters"]
        .as_array()
        .expect("subject search rows");
    assert!(!subject_rows.is_empty());
    assert!(subject_rows.iter().all(|row| row["topic_id"] == json!(rust_id)));
    assert!(subject_rows.iter().any(|row| row["id"] == json!(manual.id)));

    let editor = no_ai
        .get(format!(
            "/admin/knowledge-vault/settings?section=chapters&chapter_id={}",
            manual.id
        ))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    editor
        .equals("selected_chapter.id", manual.id)
        .equals("selected_chapter.title", "Vector spaces")
        .equals("selected_chapter.objective", "Vector embeddings")
        .equals("selected_chapter.authorship", "manual")
        .equals("selected_chapter.model", serde_json::Value::Null)
        .equals("selected_chapter.revision", manual.revision)
        .equals("selected_subject.id", rust_id);
    let editor_serialized = serde_json::to_string(&editor.page().props)?;
    assert!(editor_serialized.contains("MANUAL_SELECTED_BODY"));
    assert!(!editor_serialized.contains("UNSELECTED_BODY"));

    let create_editor = no_ai
        .get(format!(
            "/admin/knowledge-vault/settings?section=chapters&topic_id={rust_id}&objective=Vector%20embeddings"
        ))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    create_editor
        .equals("selected_subject.id", rust_id)
        .equals("chapter_objective", "Vector embeddings");
    assert!(create_editor.page().props["selected_chapter"].is_null());

    let archived = setup_app
        .scope(async || -> laravel::Result<KnowledgeChapter> {
            let title = "Archived lesson";
            create!(KnowledgeChapter {
                topic_id: rust_id,
                kind: ChapterKind::Lesson,
                objective: title,
                objective_key: key(title),
                state: ChapterState::Ready,
                attempt: 1,
                started_at: None,
                content: Some(db::Json(archive_lesson_content("ARCHIVED_BODY"))),
                model: Some("test-model".to_string()),
                generated_at: Some(laravel::now()),
                title: Some(title.to_string()),
                edited_at: None,
                archived_at: Some(laravel::now()),
            })
            .await
        })
        .await?;
    let archived_search = no_ai
        .get("/admin/knowledge-vault/settings?section=chapters&q=Archived%20lesson")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let archived_rows = archived_search.page().props["chapters"]
        .as_array()
        .expect("archived rows");
    assert_eq!(archived_rows.len(), 1);
    assert_eq!(archived_rows[0]["id"], json!(archived.id));
    assert_eq!(archived_rows[0]["state"], json!("archived"));
    assert!(!serde_json::to_string(&archived_search.page().props)?.contains("ARCHIVED_BODY"));

    setup_app
        .scope(async || -> laravel::Result<()> {
            for index in 0..27 {
                let title = format!("Paged lesson {index:02}");
                create!(KnowledgeChapter {
                    topic_id: postgres_id,
                    kind: ChapterKind::Lesson,
                    objective: title.as_str(),
                    objective_key: key(&title),
                    state: ChapterState::Ready,
                    attempt: 1,
                    started_at: None,
                    content: Some(db::Json(archive_lesson_content("PAGED_BODY_CANARY"))),
                    model: Some("test-model".to_string()),
                    generated_at: Some(laravel::now()),
                    title: Some(title.clone()),
                    edited_at: None,
                    archived_at: None,
                })
                .await?;
            }
            Ok(())
        })
        .await?;
    let first_page = no_ai
        .get("/admin/knowledge-vault/settings?section=chapters&q=Paged%20lesson")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    assert_eq!(
        first_page.page().props["chapters"]
            .as_array()
            .expect("first page")
            .len(),
        25
    );
    assert_eq!(first_page.page().props["chapter_pagination"]["total"], json!(27));
    assert_eq!(first_page.page().props["chapter_pagination"]["last_page"], json!(2));
    let second_page = no_ai
        .get("/admin/knowledge-vault/settings?section=chapters&q=Paged%20lesson&page=2")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    assert_eq!(
        second_page.page().props["chapters"]
            .as_array()
            .expect("second page")
            .len(),
        2
    );
    assert!(!serde_json::to_string(&first_page.page().props)?.contains("PAGED_BODY_CANARY"));
    assert!(!serde_json::to_string(&second_page.page().props)?.contains("PAGED_BODY_CANARY"));

    let corrupt = no_ai
        .scope(async || -> laravel::Result<KnowledgeChapter> {
            create!(KnowledgeChapter {
                topic_id: rust_id,
                kind: ChapterKind::Lesson,
                objective: "Corrupt metadata",
                objective_key: key("Corrupt metadata"),
                state: ChapterState::Ready,
                attempt: 1,
                started_at: None,
                content: Some(db::Json(archive_lesson_content("CORRUPT_METADATA_BODY"))),
                model: None::<String>,
                generated_at: Some(laravel::now()),
                title: Some("Corrupt metadata".to_string()),
                edited_at: None,
                archived_at: None,
            })
            .await
        })
        .await?;
    let corrupt_direct = no_ai
        .get(format!(
            "/admin/knowledge-vault/topics/{rust_id}?chapter={}",
            corrupt.id
        ))
        .acting_as(&admin)
        .await;
    assert_eq!(corrupt_direct.status().as_u16(), 404);
    assert!(!corrupt_direct.text().contains("CORRUPT_METADATA_BODY"));
    no_ai
        .get(format!(
            "/admin/knowledge-vault/settings?section=chapters&chapter_id={}",
            corrupt.id
        ))
        .acting_as(&admin)
        .await
        .assert_status(404);
    let corrupt_list = no_ai
        .get("/admin/knowledge-vault/settings?section=chapters&q=Corrupt%20metadata")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    corrupt_list.equals("chapters.0.state", "failed");
    assert!(!serde_json::to_string(&corrupt_list.page().props)?.contains("CORRUPT_METADATA_BODY"));

    assert_eq!(calls.load(Ordering::SeqCst), 1);
    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_management_journey(_app: Application) -> laravel::Result<()> {
    let (base, requests, calls) = counted_chapter_server(|_call, _body| {
        (
            200,
            "application/json",
            chapter_chat_body(&chapter_lesson_json("GENERATED_SECOND_BODY")),
        )
    });
    let (_database, app) = chapter_setup(&base).await?;
    let admin = app.scope(async || User::factory().admin().create().await).await?;

    async fn catalog_revision(app: &Application) -> laravel::Result<i64> {
        app.scope(async || archive_catalog_revision().await).await
    }
    assert_eq!(catalog_revision(&app).await?, 1);
    app.post("/admin/knowledge-vault/categories")
        .acting_as(&admin)
        .json(json!({"name": "Data and AI", "make_fallback": false, "revision": 1}))
        .await
        .assert_redirect();
    let data_ai = app
        .scope(async || -> laravel::Result<KnowledgeCategory> {
            KnowledgeCategory::first_where(KnowledgeCategory::name.eq("Data and AI"))
                .await?
                .ok_or_else(|| laravel::Error::new(500, std::io::Error::other("missing Data and AI category")))
        })
        .await?;
    assert_eq!(data_ai.source_label, None);
    let revision = catalog_revision(&app).await?;
    assert_eq!(revision, 2);

    app.post("/admin/knowledge-vault/subjects")
        .acting_as(&admin)
        .json(json!({
            "name": "Artificial Intelligence",
            "category_id": data_ai.id,
            "aliases": ["AI"],
            "keep_old_name": false,
            "recognize_versions": false,
            "case_sensitive": false,
            "require_review": false,
            "revision": revision,
        }))
        .await
        .assert_redirect();
    let ai = app
        .scope(async || -> laravel::Result<KnowledgeTopic> {
            KnowledgeTopic::first_where(KnowledgeTopic::name.eq("Artificial Intelligence"))
                .await?
                .ok_or_else(|| {
                    laravel::Error::new(500, std::io::Error::other("missing Artificial Intelligence subject"))
                })
        })
        .await?;
    assert_eq!(ai.status, TopicStatus::Accepted);
    assert_eq!(ai.category_id, data_ai.id);
    assert_eq!(ai.seed_key, None);
    let catalog = app.scope(async || Catalog::load().await).await?;
    assert_eq!(catalog.lookup("AI").expect("AI alias").id, ai.id);
    assert_eq!(catalog_revision(&app).await?, 3);

    let (required_pipeline, title_only_pipeline, negated_pipeline) = app
        .scope(async || -> laravel::Result<(Pipeline, Pipeline, Pipeline)> {
            let requirement = job_with_company(Some("Acme"), Some("AI Engineer"), Some("AI required."));
            let (required_pipeline, _) =
                evaluated_job(&requirement, "https://example.org/jobs/journey-requirement").await?;
            let title_only_job = job_with_company(Some("Cedar"), Some("AI Researcher"), Some("Build reliable models."));
            let (title_only_pipeline, _) =
                evaluated_job(&title_only_job, "https://example.org/jobs/journey-title-only").await?;
            let negated_job = job_with_company(
                Some("Globex"),
                Some("AI Platform Engineer"),
                Some("No AI experience required."),
            );
            let (negated_pipeline, _) =
                evaluated_job(&negated_job, "https://example.org/jobs/journey-negation").await?;
            Ok((required_pipeline, title_only_pipeline, negated_pipeline))
        })
        .await?;
    let scores_before = app.scope(async || scan_scores().await).await?;
    assert_eq!(scores_before.len(), 3);
    assert!(
        app.scope(async || extraction_for(required_pipeline.id).await)
            .await?
            .is_none()
    );

    let reindex_revision = catalog_revision(&app).await?;
    app.post("/admin/knowledge-vault/reindexes")
        .acting_as(&admin)
        .json(json!({"revision": reindex_revision}))
        .await
        .assert_redirect()
        .assert_session_has("status", "Reindex started.");
    let mut finished = false;
    for _ in 0..8 {
        let settings = app
            .get("/admin/knowledge-vault/settings?section=categories")
            .acting_as(&admin)
            .await
            .assert_ok()
            .assert_inertia();
        let reindex = &settings.page().props["reindex"];
        let remaining = reindex["remaining"].as_u64().unwrap_or_default();
        if remaining == 0 {
            finished = true;
            break;
        }
        let run_id = reindex["run_id"].as_i64().expect("reindex run id");
        let after_id = reindex["after_id"].as_i64().expect("reindex cursor");
        let response = app
            .patch(format!("/admin/knowledge-vault/reindexes/{run_id}"))
            .acting_as(&admin)
            .json(json!({"after_id": after_id}))
            .await;
        response.assert_redirect().assert_session_has(
            "status",
            if remaining == 1 {
                "Reindexed 1 saved job.".to_string()
            } else {
                format!("Reindexed {remaining} saved jobs.")
            },
        );
    }
    assert!(finished, "reindex must finish through the HTTP contract");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let scores_after = app.scope(async || scan_scores().await).await?;
    assert_eq!(scores_after, scores_before);

    let topic_page = app
        .get(format!("/admin/knowledge-vault/topics/{}", ai.id))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let topic_props = topic_page.page().props.clone();
    let postings = topic_props["topic"]["counts"]["postings"]
        .as_u64()
        .expect("AI postings");
    let title_only = topic_props["title_matches"]["rows"]
        .as_array()
        .expect("title matches")
        .len() as u64;
    assert_eq!((postings, title_only), (1, 1));
    topic_page
        .equals("title_matches.pagination.total", 1)
        .equals("title_matches.rows.0.title", "AI Researcher")
        .has_count("evidence.data", 1)
        .equals("evidence.data.0.title", "AI Engineer")
        .equals("evidence.data.0.company", "Acme")
        .equals("evidence.data.0.intent", "required");
    let required_link = app
        .scope(async || link(&required_pipeline, ai.id).await)
        .await?
        .expect("requirement link");
    assert_eq!(required_link.join.intent, "required");
    let title_link = app
        .scope(async || link(&title_only_pipeline, ai.id).await)
        .await?
        .expect("title-only link");
    assert_eq!(title_link.join.intent, "mention");
    assert!(
        app.scope(async || link(&negated_pipeline, ai.id).await)
            .await?
            .is_none()
    );
    assert!(
        app.scope(async || extraction_for(negated_pipeline.id).await)
            .await?
            .is_some()
    );

    let manual_content = lesson_content_json(
        "Explain vector embeddings.",
        vec![lesson_example("Embed a vector.", Some("    return x\n"))],
        "Try embedding a word.",
        "Vector embeddings map tokens to vectors.",
    );
    app.post("/admin/knowledge-vault/lessons")
        .acting_as(&admin)
        .json(lesson_body(
            ai.id,
            "Vector spaces",
            Some("Vector embeddings"),
            None,
            manual_content,
        ))
        .await
        .assert_redirect();
    let manual = chapter_row(&app, ai.id, &key("Vector embeddings")).await?;
    assert_eq!(manual.title.as_deref(), Some("Vector spaces"));
    assert_eq!(manual.authorship, "manual");
    assert_eq!(
        stored_lesson(&manual).examples[0].code.as_deref(),
        Some("    return x\n")
    );
    assert!(manual.model.is_none() && manual.generated_at.is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 0, "manual authoring must not call AI");

    let chapters_url = format!("/admin/knowledge-vault/topics/{}/chapters", ai.id);
    let generated_response = app
        .post(&chapters_url)
        .acting_as(&admin)
        .json(json!({"kind": "lesson", "objective": "Neural networks"}))
        .await;
    assert_eq!(
        generated_response.status().as_u16(),
        200,
        "{}",
        generated_response.text()
    );
    let generated_id = generated_response.json()["id"].as_i64().expect("generated lesson id");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let generated = chapter_row(&app, ai.id, &key("Neural networks")).await?;
    assert_eq!(generated.id, generated_id);
    assert_eq!(generated.authorship, "generated");
    assert_eq!(generated.model.as_deref(), Some("knowledge-test"));
    assert_eq!(stored_lesson(&generated).solution, "GENERATED_SECOND_BODY");

    let edited_content = lesson_content_json(
        "Edited neural networks explanation.",
        vec![lesson_example("Worked network example.", Some("    return y\n"))],
        "Edited exercise.",
        "EDITED_SECOND_BODY",
    );
    app.patch(format!("/admin/knowledge-vault/lessons/{}", generated.id))
        .acting_as(&admin)
        .json(lesson_body(
            ai.id,
            "Neural networks in practice",
            Some("Neural networks"),
            Some(generated.revision),
            edited_content.clone(),
        ))
        .await
        .assert_redirect();
    let edited = chapter_row(&app, ai.id, &key("Neural networks")).await?;
    assert_eq!(edited.authorship, "edited_generated");
    assert_eq!(edited.model, generated.model);
    assert_eq!(edited.generated_at, generated.generated_at);
    assert_eq!(edited.objective_key, generated.objective_key);
    assert_eq!(edited.title.as_deref(), Some("Neural networks in practice"));
    assert_eq!(stored_lesson(&edited).solution, "EDITED_SECOND_BODY");
    assert!(edited.edited_at.is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 1, "manual editing must not call AI");

    let rust_id = app
        .scope(async || Ok::<_, laravel::Error>(Catalog::load().await?.lookup("Rust").unwrap().id))
        .await?;
    let moved_response = app
        .patch(format!("/admin/knowledge-vault/lessons/{}", edited.id))
        .acting_as(&admin)
        .json(lesson_body(
            rust_id,
            "Neural networks in practice",
            Some("Neural networks"),
            Some(edited.revision),
            edited_content,
        ))
        .await;
    moved_response.assert_redirect().assert_redirect_to(format!(
        "/admin/knowledge-vault/topics/{rust_id}?chapter={}#handbook-chapter-heading",
        edited.id
    ));
    let moved = chapter_row(&app, rust_id, &key("Neural networks")).await?;
    assert_eq!(moved.id, edited.id);
    assert_eq!(moved.title, edited.title);
    assert_eq!(moved.content, edited.content);
    assert_eq!(moved.authorship, "edited_generated");
    assert_eq!(moved.model, edited.model);
    assert_eq!(moved.objective_key, edited.objective_key);
    assert_eq!(moved.revision, edited.revision + 1);
    assert!(chapter_rows(&app, ai.id).await?.iter().all(|row| row.id != edited.id));

    app.post(format!("/admin/knowledge-vault/archives/chapter/{}", moved.id))
        .acting_as(&admin)
        .json(json!({"revision": moved.revision}))
        .await
        .assert_redirect()
        .assert_session_has("status", "Lesson archived.");
    let archived = chapter_row(&app, rust_id, &key("Neural networks")).await?;
    assert!(archived.archived_at.is_some());
    assert_eq!(archived.revision, moved.revision + 1);
    app.get(format!(
        "/admin/knowledge-vault/topics/{rust_id}?chapter={}",
        archived.id
    ))
    .acting_as(&admin)
    .await
    .assert_status(404);
    let archived_page = app
        .get(format!("/admin/knowledge-vault/topics/{rust_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    assert!(!serde_json::to_string(&archived_page.page().props)?.contains("EDITED_SECOND_BODY"));

    app.patch(format!("/admin/knowledge-vault/archives/chapter/{}", archived.id))
        .acting_as(&admin)
        .json(json!({"revision": archived.revision}))
        .await
        .assert_redirect()
        .assert_session_has("status", "Lesson restored.");
    let restored = chapter_row(&app, rust_id, &key("Neural networks")).await?;
    assert!(restored.archived_at.is_none());
    assert_eq!(restored.revision, archived.revision + 1);
    assert_eq!(restored.content, archived.content);
    let restored_page = app
        .get(format!(
            "/admin/knowledge-vault/topics/{rust_id}?chapter={}",
            restored.id
        ))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    restored_page
        .equals("chapter.title", "Neural networks in practice")
        .equals("chapter.objective", "Neural networks")
        .equals("chapter.authorship", "edited_generated")
        .equals("chapter.model", "knowledge-test")
        .equals("chapter.content.solution", "EDITED_SECOND_BODY");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let captured: Vec<CapturedRequest> = requests.try_iter().collect();
    assert_eq!(captured.len(), 1, "only the requested lesson may call AI");
    let prompt = chapter_prompt_data(&captured[0].body);
    assert_eq!(prompt["topic"], "Artificial Intelligence");
    assert_eq!(prompt["objective"], "Neural networks");
    assert!(
        prompt["titles"]
            .as_array()
            .is_some_and(|titles| titles.iter().any(|title| title == "Vector spaces")),
        "manual title should lead the generated lesson prompt context: {}",
        prompt["titles"]
    );

    let catalog_subject_id = app
        .scope(async move || -> laravel::Result<i64> {
            let mut first_subject = 0;
            for index in 0..51 {
                let name = format!("Catalog Subject {index:02}");
                let subject = create!(KnowledgeTopic {
                    name: name.as_str(),
                    category_id: data_ai.id,
                    status: TopicStatus::Accepted,
                })
                .await?;
                if index == 0 {
                    first_subject = subject.id;
                }
                let canonical_key = key(&name);
                create!(KnowledgeTopicAlias {
                    key: &canonical_key,
                    topic_id: subject.id,
                    spelling: name.as_str(),
                })
                .await?;
                create!(KnowledgeTopicAlias {
                    key: format!("catalog alias {index:02}"),
                    topic_id: subject.id,
                    spelling: format!("Catalog Alias {index:02}"),
                })
                .await?;
            }
            for index in 0..30 {
                let name = format!("Retired Subject {index:02}");
                let subject = create!(KnowledgeTopic {
                    name: name.as_str(),
                    category_id: data_ai.id,
                    status: TopicStatus::Accepted,
                    archived_at: Some(laravel::now()),
                })
                .await?;
                let canonical_key = key(&name);
                create!(KnowledgeTopicAlias {
                    key: &canonical_key,
                    topic_id: subject.id,
                    spelling: name.as_str(),
                })
                .await?;
                create!(KnowledgeTopicAlias {
                    key: format!("retired alias {index:02}"),
                    topic_id: subject.id,
                    spelling: format!("Retired Alias {index:02}"),
                })
                .await?;
            }
            for index in 0..51 {
                let title = format!("Catalog Lesson {index:02}");
                create!(KnowledgeChapter {
                    topic_id: first_subject,
                    kind: ChapterKind::Lesson,
                    objective: title.as_str(),
                    objective_key: key(&title),
                    state: ChapterState::Ready,
                    attempt: 1,
                    started_at: None,
                    content: Some(db::Json(archive_lesson_content("CATALOG_LESSON_BODY"))),
                    model: Some("test-model".to_string()),
                    generated_at: Some(laravel::now()),
                    title: Some(title),
                    edited_at: None,
                    archived_at: None,
                })
                .await?;
            }
            for index in 0..26 {
                let title = format!("Retired Lesson {index:02}");
                create!(KnowledgeChapter {
                    topic_id: first_subject,
                    kind: ChapterKind::Lesson,
                    objective: title.as_str(),
                    objective_key: key(&title),
                    state: ChapterState::Ready,
                    attempt: 1,
                    started_at: None,
                    content: Some(db::Json(archive_lesson_content("RETIRED_LESSON_BODY"))),
                    model: Some("test-model".to_string()),
                    generated_at: Some(laravel::now()),
                    title: Some(title),
                    edited_at: None,
                    archived_at: Some(laravel::now()),
                })
                .await?;
            }
            Ok(first_subject)
        })
        .await?;
    assert!(catalog_subject_id > 0);

    let measuring = Arc::new(AtomicBool::new(false));
    let read_count = Arc::new(AtomicUsize::new(0));
    {
        let measuring = Arc::clone(&measuring);
        let read_count = Arc::clone(&read_count);
        app.scope(async move || -> laravel::Result<()> {
            db::listen(move |query| {
                if measuring.load(Ordering::SeqCst) && query.read {
                    read_count.fetch_add(1, Ordering::SeqCst);
                }
            });
            Ok(())
        })
        .await?;
    }
    async fn measured_settings(
        app: &Application,
        admin: &User,
        url: &str,
        measuring: &Arc<AtomicBool>,
        read_count: &Arc<AtomicUsize>,
    ) -> laravel::Result<(usize, serde_json::Map<String, serde_json::Value>)> {
        read_count.store(0, Ordering::SeqCst);
        measuring.store(true, Ordering::SeqCst);
        let response = app.get(url).acting_as(admin).await;
        measuring.store(false, Ordering::SeqCst);
        let queries = read_count.load(Ordering::SeqCst);
        response.assert_ok();
        let page = response.assert_inertia();
        Ok((queries, page.page().props.clone()))
    }
    const MAX_SETTINGS_QUERIES: usize = 16;

    let (categories_queries, categories_props) = measured_settings(
        &app,
        &admin,
        "/admin/knowledge-vault/settings?section=categories",
        &measuring,
        &read_count,
    )
    .await?;
    assert!(categories_queries <= MAX_SETTINGS_QUERIES, "{categories_queries}");
    assert!(
        categories_props["rows"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["name"] == "Data and AI"))
    );

    let (subjects_full_queries, subjects_full) = measured_settings(
        &app,
        &admin,
        "/admin/knowledge-vault/settings?section=subjects",
        &measuring,
        &read_count,
    )
    .await?;
    assert!(
        subjects_full["subjects"]
            .as_array()
            .is_some_and(|rows| rows.len() == 25)
    );
    assert!(
        subjects_full["subject_pagination"]["total"]
            .as_u64()
            .is_some_and(|total| total > 25)
    );
    let (subjects_one_queries, subjects_one) = measured_settings(
        &app,
        &admin,
        "/admin/knowledge-vault/settings?section=subjects&q=Catalog%20Alias%2007",
        &measuring,
        &read_count,
    )
    .await?;
    assert!(
        subjects_one["subjects"]
            .as_array()
            .is_some_and(|rows| rows.len() == 1 && rows[0]["name"] == "Catalog Subject 07")
    );
    assert_eq!(
        subjects_full_queries, subjects_one_queries,
        "subject settings must not query aliases per row"
    );
    assert!(
        subjects_full_queries <= MAX_SETTINGS_QUERIES,
        "subjects queries {subjects_full_queries}"
    );

    let (chapters_full_queries, chapters_full) = measured_settings(
        &app,
        &admin,
        "/admin/knowledge-vault/settings?section=chapters",
        &measuring,
        &read_count,
    )
    .await?;
    assert!(
        chapters_full["chapters"]
            .as_array()
            .is_some_and(|rows| rows.len() == 25)
    );
    assert!(
        chapters_full["chapter_pagination"]["total"]
            .as_u64()
            .is_some_and(|total| total > 25)
    );
    let (chapters_one_queries, chapters_one) = measured_settings(
        &app,
        &admin,
        "/admin/knowledge-vault/settings?section=chapters&q=Catalog%20Lesson%2007",
        &measuring,
        &read_count,
    )
    .await?;
    assert!(
        chapters_one["chapters"]
            .as_array()
            .is_some_and(|rows| rows.len() == 1 && rows[0]["title"] == "Catalog Lesson 07")
    );
    assert_eq!(
        chapters_full_queries, chapters_one_queries,
        "chapter settings must not query per row"
    );
    assert!(
        chapters_full_queries <= MAX_SETTINGS_QUERIES,
        "chapters queries {chapters_full_queries}"
    );

    let (archive_one_queries, archive_one) = measured_settings(
        &app,
        &admin,
        "/admin/knowledge-vault/settings?section=archive&page=1",
        &measuring,
        &read_count,
    )
    .await?;
    let archive_one_rows = archive_one["archive"].as_array().expect("archive page 1");
    assert_eq!(archive_one_rows.len(), 25);
    assert_eq!(archive_one["archive_pagination"]["total"], 56);
    assert_eq!(archive_one_rows[0]["impact"]["aliases"], 2);
    let (archive_two_queries, archive_two) = measured_settings(
        &app,
        &admin,
        "/admin/knowledge-vault/settings?section=archive&page=2",
        &measuring,
        &read_count,
    )
    .await?;
    let archive_two_rows = archive_two["archive"].as_array().expect("archive page 2");
    assert_eq!(archive_two_rows.len(), 25);
    assert!(archive_two_rows.iter().any(|row| row["kind"] == "subject"));
    assert!(archive_two_rows.iter().any(|row| row["kind"] == "chapter"));
    assert_eq!(
        archive_one_queries, archive_two_queries,
        "archive settings must not compute impacts per row"
    );
    let (archive_three_queries, archive_three) = measured_settings(
        &app,
        &admin,
        "/admin/knowledge-vault/settings?section=archive&page=3",
        &measuring,
        &read_count,
    )
    .await?;
    let archive_three_rows = archive_three["archive"].as_array().expect("archive page 3");
    assert_eq!(archive_three_rows.len(), 6);
    assert!(archive_three_queries <= archive_one_queries);
    assert!(
        archive_one_queries <= MAX_SETTINGS_QUERIES,
        "archive queries {archive_one_queries}"
    );
    let focus_subject = archive_two_rows
        .iter()
        .find(|row| row["kind"] == json!("subject"))
        .and_then(|row| row["id"].as_i64())
        .expect("archived subject on page 2");
    let focused_subject_page = app
        .get(format!(
            "/admin/knowledge-vault/settings?section=archive&topic_id={focus_subject}"
        ))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    assert_eq!(
        focused_subject_page.page().props["archive_pagination"]["page"],
        json!(2)
    );
    assert!(
        focused_subject_page.page().props["archive"]
            .as_array()
            .is_some_and(|rows| rows
                .iter()
                .any(|row| row["kind"] == json!("subject") && row["id"] == json!(focus_subject)))
    );
    let focus_chapter = archive_three_rows
        .iter()
        .find(|row| row["kind"] == json!("chapter"))
        .and_then(|row| row["id"].as_i64())
        .expect("archived lesson on page 3");
    let focused_chapter_page = app
        .get(format!(
            "/admin/knowledge-vault/settings?section=archive&chapter_id={focus_chapter}"
        ))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    assert_eq!(
        focused_chapter_page.page().props["archive_pagination"]["page"],
        json!(3)
    );
    assert!(
        focused_chapter_page.page().props["archive"]
            .as_array()
            .is_some_and(|rows| rows
                .iter()
                .any(|row| row["kind"] == json!("chapter") && row["id"] == json!(focus_chapter)))
    );
    println!(
        "knowledge_management_journey settings queries: categories={categories_queries} subjects_full={subjects_full_queries} subjects_one={subjects_one_queries} chapters_full={chapters_full_queries} chapters_one={chapters_one_queries} archive_one={archive_one_queries} archive_two={archive_two_queries} archive_three={archive_three_queries}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    Ok(())
}

#[cfg(not(feature = "standalone"))]
const RELEASE_PLATFORM_URL: &str = "https://example.org/jobs/release-platform";
#[cfg(not(feature = "standalone"))]
const RELEASE_BACKEND_URL: &str = "https://example.org/jobs/release-backend";
#[cfg(not(feature = "standalone"))]
const RELEASE_CEDAR_URL: &str = "https://example.org/jobs/release-cedar";
#[cfg(not(feature = "standalone"))]
const RELEASE_OPEN_TOFU_URL: &str = "https://example.org/jobs/release-open-tofu";

#[cfg(not(feature = "standalone"))]
fn release_case<'a>(corpus: &'a QualityCorpus, id: &str) -> &'a QualityCase {
    corpus
        .cases
        .iter()
        .find(|case| case.id == id)
        .unwrap_or_else(|| panic!("missing quality fixture case {id}"))
}

#[cfg(not(feature = "standalone"))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct ReleaseCounts {
    postings: u64,
    companies: u64,
    required: u64,
    alternative: u64,
    preferred: u64,
    responsibility: u64,
}

#[cfg(not(feature = "standalone"))]
impl ReleaseCounts {
    fn from_topic(topic: &serde_json::Value) -> Self {
        let counts = &topic["counts"];
        let field = |name: &str| {
            counts
                .get(name)
                .and_then(serde_json::Value::as_u64)
                .unwrap_or_else(|| panic!("missing count {name} in {topic}"))
        };
        Self {
            postings: field("postings"),
            companies: field("companies"),
            required: field("required"),
            alternative: field("alternative"),
            preferred: field("preferred"),
            responsibility: field("responsibility"),
        }
    }
}

#[cfg(not(feature = "standalone"))]
fn release_index_topic<'a>(props: &'a serde_json::Map<String, serde_json::Value>, name: &str) -> &'a serde_json::Value {
    props["topics"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["name"] == name))
        .unwrap_or_else(|| panic!("missing index topic {name} in {props:?}"))
}

#[cfg(not(feature = "standalone"))]
fn assert_release_evidence(
    props: &serde_json::Map<String, serde_json::Value>,
    company: &str,
    title: &str,
    intent: &str,
    quotes: &[&str],
) {
    let row = props["evidence"]["data"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|row| row["company"] == company && row["title"] == title)
        })
        .unwrap_or_else(|| panic!("missing evidence for {company} · {title} in {props:?}"));
    assert_eq!(row["intent"], intent, "intent for {company} · {title}");
    let passages = row["passages"].as_array().expect("evidence passages");
    let actual: Vec<&str> = passages
        .iter()
        .map(|passage| passage["quote"].as_str().expect("passage quote"))
        .collect();
    assert_eq!(actual, quotes, "saved quotes for {company} · {title}");
    assert!(
        row["evaluated_at"].as_str().is_some_and(|value| !value.is_empty()),
        "evaluation date is exposed for {company} · {title}"
    );
}

#[cfg(not(feature = "standalone"))]
fn release_ai_calls(
    outline: &Arc<AtomicUsize>,
    lesson: &Arc<AtomicUsize>,
    unexpected: &Arc<AtomicUsize>,
) -> (usize, usize) {
    assert_eq!(
        unexpected.load(Ordering::SeqCst),
        0,
        "no unexpected AI requests may reach the provider"
    );
    (outline.load(Ordering::SeqCst), lesson.load(Ordering::SeqCst))
}

#[cfg(not(feature = "standalone"))]
struct ReleaseSource {
    pages: std::sync::Mutex<std::collections::HashMap<String, PageExtraction>>,
    scored: ScoredJob,
}

#[cfg(not(feature = "standalone"))]
impl ReleaseSource {
    fn new(title: &str, company: &str, description: &str, url: &str, scored: ScoredJob) -> Self {
        let page = PageExtraction {
            page_type: PageType::Job,
            reason: None,
            jobs: vec![ExtractedJob {
                url: None,
                title: Some(title.into()),
                company: Some(company.into()),
                location: None,
                description: Some(description.into()),
                employment_type: None,
                salary: None,
                posted_at: None,
                apply_url: None,
                metadata: Default::default(),
                description_html: None,
            }],
        };
        Self {
            pages: std::sync::Mutex::new(std::collections::HashMap::from([(url.to_string(), page)])),
            scored,
        }
    }
}

#[cfg(not(feature = "standalone"))]
impl JobSource for ReleaseSource {
    async fn fetch(&self, url: &url::Url) -> Result<FetchedPage, FetchError> {
        Ok(FetchedPage {
            final_url: url.clone(),
            text: url.to_string(),
            raw: url.to_string(),
            content_type: "text/html".into(),
            used_browser: false,
        })
    }

    async fn extract(&self, _text: &str, source_url: &str) -> Result<PageExtraction, AiError> {
        self.pages
            .lock()
            .unwrap()
            .get(source_url)
            .cloned()
            .ok_or_else(|| AiError::InvalidResponse("missing release fixture".into()))
    }

    async fn score(&self, _cv: &Cv, _job: &JobPayload, _mode: &ScoreMode) -> Result<ScoredJob, AiError> {
        Ok(self.scored.clone())
    }

    fn model_id(&self) -> &str {
        "test/model"
    }
}

#[cfg(not(feature = "standalone"))]
fn release_scored() -> ScoredJob {
    ScoredJob {
        evaluation: Evaluation {
            score: 4.0,
            decision: Decision::Apply,
            archetype: "ai".into(),
            confidence: Confidence::High,
            summary: "Strong fit".into(),
            dimensions: vec![],
            strengths: vec![],
            gaps: vec![],
            red_flags: vec![],
            requirements: vec![],
            next_action: "Apply.".into(),
        },
        observations: Some(vec![]),
        complete: true,
    }
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_release_journey(_app: Application) -> laravel::Result<()> {
    let outline_calls = Arc::new(AtomicUsize::new(0));
    let lesson_calls = Arc::new(AtomicUsize::new(0));
    let unexpected_calls = Arc::new(AtomicUsize::new(0));
    let (base, requests) = serve_dynamic({
        let outline_calls = Arc::clone(&outline_calls);
        let lesson_calls = Arc::clone(&lesson_calls);
        let unexpected_calls = Arc::clone(&unexpected_calls);
        move |body| {
            let system = body["messages"][0]["content"].as_str().unwrap_or_default();
            if system.contains("learning outline") {
                outline_calls.fetch_add(1, Ordering::SeqCst);
                (
                    200,
                    "application/json",
                    chapter_chat_body(&chapter_outline_json(&["Ownership basics", "Borrowing", "Lifetimes"])),
                )
            } else if system.contains("one lesson chapter") {
                lesson_calls.fetch_add(1, Ordering::SeqCst);
                (
                    200,
                    "application/json",
                    chapter_chat_body(&chapter_lesson_json("RELEASE_LESSON_SOLUTION_CANARY")),
                )
            } else {
                unexpected_calls.fetch_add(1, Ordering::SeqCst);
                (
                    500,
                    "application/json",
                    json!({ "error": { "message": "UNEXPECTED_AI_CALL" } }).to_string(),
                )
            }
        }
    });
    let (database, app) = chapter_setup(&base).await?;

    let corpus: QualityCorpus =
        serde_json::from_str(include_str!("fixtures/knowledge/jobs.json")).expect("valid quality corpus");
    let platform_case = release_case(&corpus, "acme-platform-engineer");
    let backend_case = release_case(&corpus, "acme-backend-engineer");
    let cedar_case = release_case(&corpus, "cedar-systems-engineer");
    let open_tofu_case = release_case(&corpus, "unfamiliar-hint-preferred-sentence");

    let admin = app.scope(async || User::factory().admin().create().await).await?;
    let (rust_id, kubernetes_id, go_id, mentoring_id) = app
        .scope(async || -> laravel::Result<(i64, i64, i64, i64)> {
            let catalog = Catalog::load().await?;
            let platform = job_with_company(
                Some("Acme"),
                Some(&platform_case.title),
                Some(&platform_case.description),
            );
            evaluated_job(&platform, RELEASE_PLATFORM_URL).await?;
            let backend = job_with_company(Some("Acme"), Some(&backend_case.title), Some(&backend_case.description));
            evaluated_job(&backend, RELEASE_BACKEND_URL).await?;
            let cedar = job_with_company(Some("Cedar"), Some(&cedar_case.title), Some(&cedar_case.description));
            evaluated_job(&cedar, RELEASE_CEDAR_URL).await?;
            let open_tofu = job_with_company(
                Some("Orbit"),
                Some(&open_tofu_case.title),
                Some(&open_tofu_case.description),
            );
            let requirements = vec![RequirementMatch {
                requirement: "OpenTofu".into(),
                importance: Importance::Critical,
                matched: Match::Missing,
                evidence: open_tofu_case
                    .hints
                    .first()
                    .map(|hint| hint.evidence.clone())
                    .unwrap_or_default(),
            }];
            evaluated_job_with_requirements(&open_tofu, RELEASE_OPEN_TOFU_URL, requirements).await?;
            Ok((
                catalog.lookup("Rust").unwrap().id,
                catalog.lookup("Kubernetes").unwrap().id,
                catalog.lookup("Go").unwrap().id,
                catalog.lookup("Mentoring").unwrap().id,
            ))
        })
        .await?;

    let seeded = app
        .get("/admin/knowledge-vault")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    assert_eq!(seeded.page().props["remaining"], 4);
    assert_eq!(seeded.page().props["pending_count"], 0);
    assert_eq!(
        release_ai_calls(&outline_calls, &lesson_calls, &unexpected_calls),
        (0, 0)
    );

    app.post("/admin/knowledge-vault/indexes")
        .acting_as(&admin)
        .form(std::collections::HashMap::<String, String>::new())
        .await
        .assert_redirect()
        .assert_session_has("status", "Indexed 4 saved jobs.");
    assert_eq!(
        release_ai_calls(&outline_calls, &lesson_calls, &unexpected_calls),
        (0, 0)
    );

    let index_page = app
        .get("/admin/knowledge-vault")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let index_props = index_page.page().props.clone();
    assert_eq!(index_props["remaining"], 0);
    assert_eq!(index_props["pending_count"], 1);
    let rust = ReleaseCounts::from_topic(release_index_topic(&index_props, "Rust"));
    assert_eq!(
        (rust.postings, rust.companies, rust.required, rust.alternative),
        (3, 2, 2, 1)
    );
    assert_eq!((rust.preferred, rust.responsibility), (0, 0));
    let kubernetes = ReleaseCounts::from_topic(release_index_topic(&index_props, "Kubernetes"));
    let go = ReleaseCounts::from_topic(release_index_topic(&index_props, "Go"));
    assert_eq!((kubernetes.postings, go.alternative), (2, 1));
    assert_eq!(
        (kubernetes.companies, kubernetes.required, kubernetes.preferred),
        (2, 1, 1)
    );

    let rust_page = app
        .get(format!("/admin/knowledge-vault/topics/{rust_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let rust_props = rust_page.page().props.clone();
    let rust_show = ReleaseCounts::from_topic(&rust_props["topic"]);
    assert_eq!(
        (
            rust_show.postings,
            rust_show.companies,
            rust_show.required,
            rust_show.alternative
        ),
        (3, 2, 2, 1)
    );
    assert_eq!(rust_props["evidence"]["data"].as_array().unwrap().len(), 3);
    assert_release_evidence(
        &rust_props,
        "Acme",
        "Platform Engineer",
        "alternative",
        &["Rust or Go required."],
    );
    assert_release_evidence(&rust_props, "Acme", "Backend Engineer", "required", &["Rust required."]);
    assert_release_evidence(
        &rust_props,
        "Cedar",
        "Systems Engineer",
        "required",
        &["Rust required."],
    );

    let kube_props = app
        .get(format!("/admin/knowledge-vault/topics/{kubernetes_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .page()
        .props
        .clone();
    assert_eq!(kube_props["evidence"]["data"].as_array().unwrap().len(), 2);
    assert_release_evidence(
        &kube_props,
        "Acme",
        "Platform Engineer",
        "preferred",
        &["K8s is a plus."],
    );
    assert_release_evidence(
        &kube_props,
        "Cedar",
        "Systems Engineer",
        "required",
        &["Kubernetes (K8s) required."],
    );

    let go_props = app
        .get(format!("/admin/knowledge-vault/topics/{go_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .page()
        .props
        .clone();
    let go_show = ReleaseCounts::from_topic(&go_props["topic"]);
    assert_eq!((go_show.postings, go_show.alternative, go_show.companies), (1, 1, 1));
    assert_eq!(go_props["evidence"]["data"].as_array().unwrap().len(), 1);
    assert_release_evidence(
        &go_props,
        "Acme",
        "Platform Engineer",
        "alternative",
        &["Rust or Go required."],
    );
    app.scope(async || -> laravel::Result<()> {
        let cedar = Pipeline::first_where(Pipeline::url.eq(RELEASE_CEDAR_URL))
            .await?
            .expect("cedar pipeline");
        let saved_job: JobPayload = serde_json::from_value(cedar.payload.clone().expect("saved payload"))?;
        assert_eq!(saved_job.title.as_deref(), Some(cedar_case.title.as_str()));
        assert_eq!(saved_job.description.as_deref(), Some(cedar_case.description.as_str()));
        let catalog = Catalog::load().await?;
        let findings = classify(&catalog, &saved_job, &[]);
        let excluded = finding(&findings, "Go").expect("excluded Go finding");
        assert_eq!(excluded.intent, Intent::Excluded);
        assert_eq!(excluded.passages[0].excerpt, "No prior Go experience necessary.");
        assert!(link(&cedar, go_id).await?.is_none());
        Ok(())
    })
    .await?;

    let mentoring_props = app
        .get(format!("/admin/knowledge-vault/topics/{mentoring_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .page()
        .props
        .clone();
    let mentoring = ReleaseCounts::from_topic(&mentoring_props["topic"]);
    assert_eq!(
        (mentoring.postings, mentoring.responsibility, mentoring.companies),
        (1, 1, 1)
    );
    assert_release_evidence(
        &mentoring_props,
        "Acme",
        "Backend Engineer",
        "responsibility",
        &["Mentor junior engineers."],
    );

    let suggestions_page = app
        .get("/admin/knowledge-vault/suggestions")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let suggestions_props = suggestions_page.page().props.clone();
    assert_eq!(suggestions_props["pending_count"], 1);
    let suggestions = suggestions_props["suggestions"].as_array().unwrap();
    assert_eq!(suggestions.len(), 1);
    let suggestion = &suggestions[0];
    assert_eq!(suggestion["name"], "OpenTofu");
    let suggestion_id = suggestion["id"].as_i64().expect("OpenTofu suggestion id");
    assert_eq!(suggestion["counts"]["postings"], 1);
    assert_eq!(suggestion["counts"]["preferred"], 1);
    assert_eq!(suggestion["decisions"], json!(["accept", "merge", "dismiss"]));
    let excerpts = suggestion["excerpts"].as_array().unwrap();
    assert_eq!(excerpts.len(), 1);
    assert_eq!(excerpts[0]["quote"], "Experience with OpenTofu is a plus.");
    assert_eq!(excerpts[0]["company"], "Orbit");
    assert_eq!(excerpts[0]["title"], "Site Reliability Engineer");
    assert_eq!(excerpts[0]["intent"], "preferred");
    assert_eq!(
        release_ai_calls(&outline_calls, &lesson_calls, &unexpected_calls),
        (0, 0)
    );

    app.patch(format!("/admin/knowledge-vault/suggestions/{suggestion_id}"))
        .acting_as(&admin)
        .from("/admin/knowledge-vault/suggestions")
        .form([("action", "accept")])
        .await
        .assert_redirect();
    assert_eq!(
        release_ai_calls(&outline_calls, &lesson_calls, &unexpected_calls),
        (0, 0)
    );
    let open_tofu_page = app
        .get(format!("/admin/knowledge-vault/topics/{suggestion_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let open_tofu_props = open_tofu_page.page().props.clone();
    let open_tofu = ReleaseCounts::from_topic(&open_tofu_props["topic"]);
    assert_eq!(
        (open_tofu.postings, open_tofu.preferred, open_tofu.companies),
        (1, 1, 1)
    );
    assert_release_evidence(
        &open_tofu_props,
        "Orbit",
        "Site Reliability Engineer",
        "preferred",
        &["Experience with OpenTofu is a plus."],
    );
    let reviewed_suggestions = app
        .get("/admin/knowledge-vault/suggestions")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    assert_eq!(reviewed_suggestions.page().props["pending_count"], 0);
    assert!(
        reviewed_suggestions.page().props["suggestions"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        release_ai_calls(&outline_calls, &lesson_calls, &unexpected_calls),
        (0, 0)
    );

    let chapters_url = format!("/admin/knowledge-vault/topics/{rust_id}/chapters");
    let outline_response = app
        .post(&chapters_url)
        .acting_as(&admin)
        .json(json!({ "kind": "outline" }))
        .await;
    assert_eq!(outline_response.status().as_u16(), 200, "{}", outline_response.text());
    let outline_body = outline_response.json();
    let outline_id = outline_body["id"].as_i64().expect("outline id");
    assert_eq!(outline_body.as_object().unwrap().len(), 1);
    assert_eq!(
        release_ai_calls(&outline_calls, &lesson_calls, &unexpected_calls),
        (1, 0)
    );

    let lesson_response = app
        .post(&chapters_url)
        .acting_as(&admin)
        .json(json!({ "kind": "lesson", "objective": "Ownership basics" }))
        .await;
    assert_eq!(lesson_response.status().as_u16(), 200, "{}", lesson_response.text());
    let lesson_body = lesson_response.json();
    let lesson_id = lesson_body["id"].as_i64().expect("lesson id");
    assert_ne!(lesson_id, outline_id);
    assert_eq!(
        release_ai_calls(&outline_calls, &lesson_calls, &unexpected_calls),
        (1, 1)
    );

    let reopened = app
        .get(format!("/admin/knowledge-vault/topics/{rust_id}?chapter={lesson_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let reopened_props = reopened.page().props.clone();
    let reopened_rust = ReleaseCounts::from_topic(&reopened_props["topic"]);
    assert_eq!(
        (
            reopened_rust.postings,
            reopened_rust.companies,
            reopened_rust.required,
            reopened_rust.alternative
        ),
        (3, 2, 2, 1)
    );
    assert_eq!(reopened_props["evidence"]["data"].as_array().unwrap().len(), 3);
    assert_eq!(reopened_props["outline"]["id"], outline_id);
    assert_eq!(reopened_props["outline"]["state"], "ready");
    assert_eq!(reopened_props["outline"]["model"], "knowledge-test");
    assert!(reopened_props["outline"]["generated_at"].is_string());
    let objectives = reopened_props["outline"]["objectives"].as_array().unwrap();
    assert_eq!(objectives.len(), 3);
    assert_eq!(objectives[0]["objective"], "Ownership basics");
    assert_eq!(objectives[0]["chapter_id"], lesson_id);
    assert_eq!(objectives[1]["objective"], "Borrowing");
    assert_eq!(objectives[1]["chapter_id"], serde_json::Value::Null);
    assert_eq!(objectives[2]["objective"], "Lifetimes");
    assert_eq!(objectives[2]["chapter_id"], serde_json::Value::Null);
    assert_eq!(reopened_props["chapter"]["id"], lesson_id);
    assert_eq!(reopened_props["chapter"]["kind"], "lesson");
    assert_eq!(reopened_props["chapter"]["objective"], "Ownership basics");
    assert_eq!(
        reopened_props["chapter"]["content"]["solution"],
        "RELEASE_LESSON_SOLUTION_CANARY"
    );
    assert_eq!(reopened_props["chapter"]["model"], "knowledge-test");
    assert!(reopened_props["chapter"]["generated_at"].is_string());
    assert_eq!(reopened_props["chapters"].as_array().unwrap().len(), 2);
    assert_eq!(
        release_ai_calls(&outline_calls, &lesson_calls, &unexpected_calls),
        (1, 1)
    );

    let outline_only = app
        .get(format!("/admin/knowledge-vault/topics/{rust_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    assert!(outline_only.page().props["chapter"].is_null());
    assert_eq!(outline_only.page().props["outline"]["id"], outline_id);
    assert_eq!(
        release_ai_calls(&outline_calls, &lesson_calls, &unexpected_calls),
        (1, 1)
    );

    let source = ReleaseSource::new(
        "Platform Engineer",
        "Acme",
        "Rust required. K8s is a plus.",
        RELEASE_PLATFORM_URL,
        release_scored(),
    );
    app.scope(async || -> laravel::Result<()> {
        let cv = Cv::query().first_or_fail().await?;
        let rescored = scan_url(
            &source,
            &cv,
            RELEASE_PLATFORM_URL,
            &ScanOptions {
                force: true,
                max_jobs: 20,
            },
        )
        .await?;
        assert!(matches!(rescored.outcomes[0], Outcome::Evaluated { .. }));
        Ok(())
    })
    .await?;
    assert_eq!(
        release_ai_calls(&outline_calls, &lesson_calls, &unexpected_calls),
        (1, 1)
    );

    let after_rescore = app
        .get(format!("/admin/knowledge-vault/topics/{rust_id}?chapter={lesson_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let after_props = after_rescore.page().props.clone();
    let rescored_rust = ReleaseCounts::from_topic(&after_props["topic"]);
    assert_eq!(
        (
            rescored_rust.postings,
            rescored_rust.companies,
            rescored_rust.required,
            rescored_rust.alternative
        ),
        (3, 2, 3, 0)
    );
    assert_eq!(after_props["evidence"]["data"].as_array().unwrap().len(), 3);
    assert_release_evidence(
        &after_props,
        "Acme",
        "Platform Engineer",
        "required",
        &["Rust required."],
    );
    assert_release_evidence(
        &after_props,
        "Acme",
        "Backend Engineer",
        "required",
        &["Rust required."],
    );
    assert_release_evidence(
        &after_props,
        "Cedar",
        "Systems Engineer",
        "required",
        &["Rust required."],
    );
    assert_eq!(after_props["outline"]["id"], outline_id);
    assert_eq!(after_props["chapter"]["id"], lesson_id);
    assert_eq!(
        after_props["chapter"]["content"]["solution"],
        "RELEASE_LESSON_SOLUTION_CANARY"
    );
    let go_after_props = app
        .get(format!("/admin/knowledge-vault/topics/{go_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia()
        .page()
        .props
        .clone();
    let go_after = ReleaseCounts::from_topic(&go_after_props["topic"]);
    assert_eq!((go_after.postings, go_after.alternative), (0, 0));
    assert!(go_after_props["evidence"]["data"].as_array().unwrap().is_empty());

    let offline = database.app(None);
    let offline_page = offline
        .get(format!("/admin/knowledge-vault/topics/{rust_id}?chapter={lesson_id}"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    let offline_props = offline_page.page().props.clone();
    assert_eq!(offline_props["ai_configured"], false);
    assert_eq!(offline_props["outline"]["id"], outline_id);
    assert_eq!(offline_props["chapter"]["id"], lesson_id);
    assert_eq!(
        offline_props["chapter"]["content"]["solution"],
        "RELEASE_LESSON_SOLUTION_CANARY"
    );

    let captured: Vec<CapturedRequest> = requests.try_iter().collect();
    assert_eq!(captured.len(), 2, "only the requested outline and lesson may call AI");
    let prompts: Vec<serde_json::Value> = captured
        .iter()
        .map(|request| chapter_prompt_data(&request.body))
        .collect();
    assert!(prompts.iter().any(|prompt| prompt["topic"] == "Rust"
        && prompt.get("objective").is_none()
        && prompt["titles"].as_array().is_some_and(|titles| titles.is_empty())));
    assert!(prompts.iter().any(|prompt| {
        prompt["topic"] == "Rust"
            && prompt["objective"] == "Ownership basics"
            && prompt["titles"]
                .as_array()
                .is_some_and(|titles| titles.iter().any(|title| title == "Ownership basics"))
    }));
    let prompt_text = captured
        .iter()
        .map(|request| request.body.to_string())
        .collect::<String>();
    assert!(!prompt_text.contains("Rust or Go required."));
    assert!(!prompt_text.contains("Cedar"));

    let outline_calls = outline_calls.load(Ordering::SeqCst);
    let lesson_calls = lesson_calls.load(Ordering::SeqCst);
    assert_eq!((outline_calls, lesson_calls), (1, 1));
    assert_eq!(unexpected_calls.load(Ordering::SeqCst), 0);
    Ok(())
}

#[cfg(not(feature = "standalone"))]
async fn seed_release_postings(
    app: &Application,
    start: usize,
    count: usize,
    focus_topic: Option<i64>,
) -> laravel::Result<()> {
    app.scope(async move || -> laravel::Result<()> {
        let cv = Cv::query().first_or_fail().await?;
        let topics = KnowledgeTopic::query()
            .filter(KnowledgeTopic::status.eq(TopicStatus::Accepted))
            .order_by(KnowledgeTopic::id.asc())
            .limit(25)
            .get()
            .await?;
        assert_eq!(topics.len(), 25, "query cost fixture needs at least 25 accepted topics");
        let focus = focus_topic.map(|id| topics.iter().find(|topic| topic.id == id).cloned().unwrap());
        let evaluation = Evaluation {
            score: 4.0,
            decision: Decision::Apply,
            archetype: "ai".into(),
            confidence: Confidence::High,
            summary: "Strong fit".into(),
            dimensions: vec![],
            strengths: vec![],
            gaps: vec![],
            red_flags: vec![],
            requirements: vec![],
            next_action: "Apply.".into(),
        };
        db::transaction(async move |_| {
            for index in start..start + count {
                let topic = focus.as_ref().unwrap_or(&topics[index % 25]);
                let url = format!("https://example.org/jobs/release-cost-{index}");
                let title = format!("Engineer {index}");
                let company = format!("Company {}", index % 17);
                let description = format!("{} required.", topic.name);
                let job = JobPayload {
                    title: Some(title.clone()),
                    company: Some(company.clone()),
                    location: None,
                    description: Some(description.clone()),
                    employment_type: None,
                    salary: None,
                    posted_at: None,
                    apply_url: None,
                    page_type: PageType::Job,
                    raw_text: String::new(),
                    extra: Default::default(),
                };
                let pipeline = create!(Pipeline {
                    url: &url,
                    original_url: &url,
                    status: PipelineStatus::Evaluated,
                    payload: Some(serde_json::to_value(&job)?),
                })
                .await?;
                let scan = create!(Scan {
                    pipeline_id: pipeline.id,
                    cv_id: cv.id,
                    score: 4.0,
                    decision: Decision::Apply,
                    archetype: "ai",
                    confidence: Confidence::High,
                    summary: "Strong fit",
                    evaluation: db::Json(evaluation.clone()),
                    model: "test/model",
                    evaluated_at: laravel::now(),
                })
                .await?;
                let extraction = create!(KnowledgeExtraction {
                    pipeline_id: pipeline.id,
                    scan_id: scan.id,
                    fingerprint: format!("release-cost-{index}"),
                    contract: EXTRACTION_CONTRACT,
                    observations: None::<serde_json::Value>,
                    complete: false,
                    company: Some(company.clone()),
                    company_key: Some(key(&company)),
                    title: Some(title.clone()),
                    title_key: Some(key(&title)),
                })
                .await?;
                let passage = Passage {
                    field: Field::Description,
                    excerpt: description.clone(),
                    span: 0..description.len(),
                    intent: Intent::Required,
                    heading: None,
                    version: None,
                    group: None,
                };
                let evidence = joined!(TopicEvidence {
                    extraction_id: extraction.id,
                    intent: "required",
                    passages: db::Json(vec![serde_json::to_value(passage)?]),
                    decision: None::<String>,
                });
                pipeline.topics().attach((topic, evidence)).await?;
            }
            Ok(())
        })
        .await
    })
    .await
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_release_query_cost(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    seed_release_postings(&app, 0, 25, None).await?;

    let measuring = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let read_count = Arc::new(AtomicUsize::new(0));
    {
        let measuring = Arc::clone(&measuring);
        let read_count = Arc::clone(&read_count);
        app.scope(async move || -> laravel::Result<()> {
            db::listen(move |query| {
                if measuring.load(Ordering::SeqCst) && query.read {
                    read_count.fetch_add(1, Ordering::SeqCst);
                }
            });
            Ok(())
        })
        .await?;
    }

    measuring.store(false, Ordering::SeqCst);
    read_count.store(0, Ordering::SeqCst);
    measuring.store(true, Ordering::SeqCst);
    let small_started = Instant::now();
    let small_response = app.get("/admin/knowledge-vault").acting_as(&admin).await;
    let small_elapsed = small_started.elapsed();
    measuring.store(false, Ordering::SeqCst);
    let small_query_count = read_count.load(Ordering::SeqCst);
    small_response.assert_ok();
    let small_page = small_response.assert_inertia();
    let small_rows = small_page.page().props["topics"].as_array().unwrap();
    let small_props_bytes = serde_json::to_vec(&small_page.page().props)?.len();
    let small_response_bytes = small_response.text().len();
    assert_eq!(small_rows.len(), 25);

    seed_release_postings(&app, 25, 975, None).await?;
    app.scope(async || -> laravel::Result<()> {
        assert_eq!(db::table("pipelines").count().await?, 1000);
        let linked_topics = db::table("knowledge_topic_pipeline")
            .select(["topic_id"])
            .distinct()
            .count()
            .await?;
        assert_eq!(linked_topics, 25);
        Ok(())
    })
    .await?;

    measuring.store(false, Ordering::SeqCst);
    read_count.store(0, Ordering::SeqCst);
    measuring.store(true, Ordering::SeqCst);
    let large_started = Instant::now();
    let large_response = app.get("/admin/knowledge-vault").acting_as(&admin).await;
    let large_elapsed = large_started.elapsed();
    measuring.store(false, Ordering::SeqCst);
    let large_query_count = read_count.load(Ordering::SeqCst);
    large_response.assert_ok();
    let large_page = large_response.assert_inertia();
    let large_rows = large_page.page().props["topics"].as_array().unwrap();
    let large_props_bytes = serde_json::to_vec(&large_page.page().props)?.len();
    let large_response_bytes = large_response.text().len();
    println!(
        "knowledge_release_query_cost small: postings=25 rows={} queries={} time_ms={:.3} props_bytes={} response_bytes={}",
        small_rows.len(),
        small_query_count,
        small_elapsed.as_secs_f64() * 1000.0,
        small_props_bytes,
        small_response_bytes
    );
    println!(
        "knowledge_release_query_cost large: postings=1000 rows={} queries={} time_ms={:.3} props_bytes={} response_bytes={}",
        large_rows.len(),
        large_query_count,
        large_elapsed.as_secs_f64() * 1000.0,
        large_props_bytes,
        large_response_bytes
    );

    let rows = large_rows;
    assert_eq!(rows.len(), 25);
    assert_eq!(large_query_count, small_query_count);
    let first = ReleaseCounts::from_topic(&rows[0]);
    assert_eq!(first.postings, 40);
    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test(app = sqlite)]
async fn knowledge_release_evidence_cost(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let rust_id = KnowledgeTopic::first_where(KnowledgeTopic::name.eq("Rust"))
        .await?
        .expect("Rust topic")
        .id;
    seed_release_postings(&app, 0, 1000, Some(rust_id)).await?;
    app.scope(async || -> laravel::Result<()> {
        assert_eq!(
            db::table("knowledge_topic_pipeline")
                .filter(db::col("topic_id").eq(rust_id))
                .count()
                .await?,
            1000
        );
        Ok(())
    })
    .await?;

    let measuring = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let read_count = Arc::new(AtomicUsize::new(0));
    {
        let measuring = Arc::clone(&measuring);
        let read_count = Arc::clone(&read_count);
        app.scope(async move || -> laravel::Result<()> {
            db::listen(move |query| {
                if measuring.load(Ordering::SeqCst) && query.read {
                    read_count.fetch_add(1, Ordering::SeqCst);
                }
            });
            Ok(())
        })
        .await?;
    }

    measuring.store(true, Ordering::SeqCst);
    let started = Instant::now();
    let response = app
        .get(format!("/admin/knowledge-vault/topics/{rust_id}"))
        .acting_as(&admin)
        .await;
    let elapsed = started.elapsed();
    measuring.store(false, Ordering::SeqCst);
    let full_queries = read_count.load(Ordering::SeqCst);
    response.assert_ok();
    let page = response.assert_inertia();
    let props_bytes = serde_json::to_vec(&page.page().props)?.len();
    let response_bytes = response.text().len();
    page.has_count("evidence.data", 3)
        .equals("topic.counts.postings", 1000)
        .equals("pagination.total", 1000);
    let next_cursor = page
        .page()
        .metadata
        .scroll_props
        .get("evidence")
        .and_then(|scroll| scroll.metadata.next_page.as_ref())
        .and_then(serde_json::Value::as_str)
        .expect("next cursor")
        .to_string();

    read_count.store(0, Ordering::SeqCst);
    measuring.store(true, Ordering::SeqCst);
    let started = Instant::now();
    let partial = app
        .get(format!("/admin/knowledge-vault/topics/{rust_id}?cursor={next_cursor}"))
        .header("x-inertia", "true")
        .header("x-inertia-version", page.page().version.clone())
        .header("x-inertia-partial-component", "admin/Knowledge/Show")
        .header("x-inertia-partial-data", "evidence")
        .header("x-inertia-infinite-scroll-merge-intent", "append")
        .acting_as(&admin)
        .await;
    let partial_elapsed = started.elapsed();
    measuring.store(false, Ordering::SeqCst);
    let partial_queries = read_count.load(Ordering::SeqCst);
    partial.assert_ok();
    let partial_page = partial.assert_inertia();
    let partial_props_bytes = serde_json::to_vec(&partial_page.page().props)?.len();
    let partial_response_bytes = partial.text().len();
    partial_page
        .has_count("evidence.data", 25)
        .missing("navigation")
        .missing("topic")
        .missing("paths")
        .missing("resources")
        .missing("chapters");
    assert!(partial_page.page().metadata.scroll_props.contains_key("evidence"));
    assert!(partial_queries < full_queries);

    println!(
        "knowledge_release_evidence_cost: postings=1000 full_rows=3 full_queries={} full_time_ms={:.3} full_props_bytes={} full_response_bytes={} next_rows=25 next_queries={} next_time_ms={:.3} next_props_bytes={} next_response_bytes={}",
        full_queries,
        elapsed.as_secs_f64() * 1000.0,
        props_bytes,
        response_bytes,
        partial_queries,
        partial_elapsed.as_secs_f64() * 1000.0,
        partial_props_bytes,
        partial_response_bytes
    );

    seed_release_postings(&app, 1000, 9000, Some(rust_id)).await?;
    read_count.store(0, Ordering::SeqCst);
    measuring.store(true, Ordering::SeqCst);
    let started = Instant::now();
    let response = app
        .get(format!("/admin/knowledge-vault/topics/{rust_id}"))
        .acting_as(&admin)
        .await;
    let ten_thousand_elapsed = started.elapsed();
    measuring.store(false, Ordering::SeqCst);
    let ten_thousand_queries = read_count.load(Ordering::SeqCst);
    response.assert_ok();
    let page = response.assert_inertia();
    let ten_thousand_props_bytes = serde_json::to_vec(&page.page().props)?.len();
    let ten_thousand_response_bytes = response.text().len();
    page.has_count("evidence.data", 3)
        .equals("topic.counts.postings", 10000)
        .equals("pagination.total", 10000);
    println!(
        "knowledge_release_evidence_cost: postings=10000 full_rows=3 full_queries={} full_time_ms={:.3} full_props_bytes={} full_response_bytes={}",
        ten_thousand_queries,
        ten_thousand_elapsed.as_secs_f64() * 1000.0,
        ten_thousand_props_bytes,
        ten_thousand_response_bytes
    );
    Ok(())
}
