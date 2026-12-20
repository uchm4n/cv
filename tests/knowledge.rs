use app::models::{
    Confidence, Cv, Decision, JobPayload, KnowledgeExtraction, KnowledgeResource, KnowledgeTopic, KnowledgeTopicAlias,
    KnowledgeTopicRelation, PageType, Pipeline, PipelineStatus, Scan, TopicEvidence, TopicStatus,
};
use app::services::knowledge::{Catalog, Field, Mention, enabled, key};
use laravel::db;
use laravel::model::{create, joined};
use laravel::testing::prelude::*;
use serde_json::json;

fn sqlite() -> Application {
    app::testing::configure()
        .with_env("DATABASE_URL", "sqlite::memory:")
        .create()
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

#[laravel::test(app = sqlite)]
async fn knowledge_catalog_rejects_cycle(_app: Application) -> laravel::Result<()> {
    let a = create!(KnowledgeTopic {
        name: "A",
        category: "Other",
        status: TopicStatus::Accepted
    })
    .await?;
    let b = create!(KnowledgeTopic {
        name: "B",
        category: "Other",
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

#[laravel::test]
async fn knowledge_postgres_disabled(_app: Application) -> laravel::Result<()> {
    if app::testing::postgres_url().is_none() {
        return Ok(());
    }
    assert!(!enabled()?);
    let vault_table_count: i64 = db::query!(
        "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = current_schema() AND starts_with(table_name, 'knowledge_')"
    )
    .scalar()
    .await?
    .unwrap();
    assert_eq!(vault_table_count, 0);
    Ok(())
}
