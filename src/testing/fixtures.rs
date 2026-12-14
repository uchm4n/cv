use laravel::db::{Json, seeder};
use laravel::model::create;

use crate::config::services::Cv as CvConfig;
use crate::models::{Certificate, Cv, CvType, Education, Project, SkillGroup, WorkExperience, WorkType};

// Seeder names are global, including the hosted `cv` command.
pub use fictional_profiles as cv;

#[seeder]
pub async fn fictional_profiles() -> laravel::Result<()> {
    if !matches!(laravel::config().app.env, laravel::config::app::Environment::Testing) {
        return Err(laravel::Error::new(
            500,
            std::io::Error::other("CV fixtures require APP_ENV=testing"),
        ));
    }
    let selected = laravel::config().section::<CvConfig>().cv_type;
    for kind in [CvType::FullStackDeveloper, CvType::AiDeveloper] {
        let (role, summary, focus) = match kind {
            CvType::Custom => unreachable!(),
            CvType::FullStackDeveloper => (
                "Full Stack Engineer",
                "I build accessible tools for community libraries. Over <strong>12+</strong> years I have worked on catalog search, circulation systems and public web applications.",
                "Built a <strong>shared catalog</strong> that lets readers reserve books across branches without creating another account.",
            ),
            CvType::AiDeveloper => (
                "Applied AI Engineer",
                "I design <strong>search and recommendation</strong> systems that connect readers with books, from training data through deployment and evaluation.",
                "Trained a multilingual ranking model on anonymized search sessions and evaluated its accuracy against librarian selections.",
            ),
        };
        let base = Cv::first_or_create(
            Cv::cv_type.eq(kind) & Cv::pipeline_id.is_null(),
            create!(Cv {
                cv_type: kind,
                profile_name: kind.label(),
                full_name: "Alex Example",
                role: role,
                location: "Brookhaven, Exampleland",
                linkedin_url: "https://linkedin.com/in/alex-example",
                github_url: "https://github.com/alex-example",
                summary: summary,
                work_history: Json(history(focus)),
                skills: Json(skills(kind)),
                projects: Json(projects()),
                education: Json(education()),
                certificates: Json(vec![
                    Certificate {
                        name: "Cloud Architecture".into(),
                        url: "https://example.org/cloud".into()
                    },
                    Certificate {
                        name: "Accessible Design".into(),
                        url: "https://example.org/design".into()
                    },
                ]),
            }),
        )
        .await?;
        if kind == selected && crate::support::cvs::active().await?.is_none() {
            crate::support::cvs::activate(&base).await?;
        }
    }
    Ok(())
}

fn history(focus: &str) -> Vec<WorkExperience> {
    let jobs: [(_, _, _, _, _, _, &[&str]); 5] = [
        (
            "Paper Lantern",
            "lantern",
            "Lead Engineer",
            "Library software",
            "2023-04",
            None,
            &[
                focus,
                "Introduced automated loan reminders with delivery receipts, reducing calls to the front desk during peak hours.",
                "Moved catalog indexing to background workers so large imports no longer interrupted searches or checkout.",
                "Designed and shipped an accessible reservation calendar with keyboard navigation and screen reader support.",
                "Paired with librarians to prototype a dashboard for tracking overdue items and managing replacement requests.",
                "Added request tracing across the API and worker fleet to isolate slow queries during the annual reading festival.",
                "Coached four engineers through their first production releases and organized a weekly design review.",
                "Published a versioned API for partner libraries with examples and contract tests for each supported client.",
            ],
        ),
        (
            "Maple Works",
            "maple",
            "Software Engineer",
            "Education technology",
            "2020-01",
            Some("2023-03"),
            &[
                "Built classroom reading lists with collaborative editing and offline access for students on shared devices.",
                "Replaced a nightly export with incremental updates so teachers could see progress after each assignment.",
                "Designed a reporting pipeline to aggregate class participation without retaining individual reading histories.",
                "Introduced visual regression checks for the student portal across desktop, tablet and mobile layouts.",
            ],
        ),
        (
            "River Press",
            "river",
            "Web Developer",
            "Independent publishing",
            "2017-06",
            Some("2019-12"),
            &[
                "Built an editorial workflow for reviewers to annotate chapters and compare revisions directly in the browser.",
                "Migrated the publishing archive to object storage with checksums and a resumable transfer utility.",
                "Optimized image delivery for illustrated books by generating responsive thumbnails at upload time.",
                "Developed a preview service for testing digital editions before distribution to partner stores.",
                "Added integration tests for payment retries and refunds across multiple currencies.",
                "Improved title discovery by indexing alternate spellings, translations and author pseudonyms.",
            ],
        ),
        (
            "Field Notes",
            "field",
            "Developer",
            "Mapping tools",
            "2014-09",
            Some("2017-05"),
            &[
                "Created interactive maps of local archives with filters for subject, collection size and opening hours.",
                "Delivered an offline survey application that synchronized notes when volunteers returned to the office.",
                "Automated validation of incoming map data and sent actionable reports to regional coordinators.",
                "Maintained deployment scripts and database backups for community installations.",
            ],
        ),
        (
            "Ink Mill",
            "mill",
            "Junior Developer",
            "Printing services",
            "2012-07",
            Some("2014-08"),
            &[
                "Implemented order tracking and email confirmations for a small print shop serving independent authors.",
                "Added a browser preview for print layouts to catch margin and page size errors before submission.",
            ],
        ),
    ];
    jobs.into_iter()
        .enumerate()
        .map(
            |(i, (company, slug, position, tagline, start, end, bullets))| WorkExperience {
                company: company.into(),
                company_url: format!("https://{slug}.example.org"),
                position: position.into(),
                tagline: tagline.into(),
                location: "Brookhaven".into(),
                work_type: if i < 2 { WorkType::Remote } else { WorkType::Onsite },
                start_date: start.into(),
                end_date: end.map(String::from),
                bullets: bullets.iter().copied().map(String::from).collect(),
            },
        )
        .collect()
}

fn skills(kind: CvType) -> Vec<SkillGroup> {
    let specialty = match kind {
        CvType::Custom => unreachable!(),
        CvType::FullStackDeveloper => ("Backend", "Rust, PHP, Laravel, Python, REST, GraphQL"),
        CvType::AiDeveloper => ("Machine Learning", "Python, PyTorch, Embeddings, Ranking, Evaluation"),
    };
    [
        specialty,
        ("Frontend", "React, TypeScript, HTML, CSS, Tailwind"),
        ("Storage", "PostgreSQL, SQLite, Redis, Elasticsearch"),
        ("Infrastructure", "Linux, Docker, Ansible, Terraform"),
        ("Testing", "Playwright, Vitest, PHPUnit"),
        ("Practices", "Code review, Accessibility, Observability"),
    ]
    .into_iter()
    .map(|(title, items)| SkillGroup {
        title: title.into(),
        items: items.split(", ").map(String::from).collect(),
    })
    .collect()
}

fn projects() -> Vec<Project> {
    [
        (
            "Shelf",
            "A personal reading tracker with public lists, barcode scanning and offline synchronization.",
        ),
        (
            "Atlas",
            "An interactive directory of neighborhood book exchanges with volunteer-maintained opening hours.",
        ),
        (
            "Index",
            "A command-line tool for searching digital book collections and exporting annotated bibliographies.",
        ),
    ]
    .into_iter()
    .map(|(name, description)| Project {
        name: name.into(),
        url: format!("https://example.org/{}", name.to_lowercase()),
        description: description.into(),
    })
    .collect()
}

fn education() -> Vec<Education> {
    [
        ("Brookhaven Institute", "2008", "2012", "BSc Computer Science"),
        ("Meadow College", "2015", "2016", "Information Retrieval"),
    ]
    .into_iter()
    .map(|(institution, start, end, description)| Education {
        institution: institution.into(),
        location: "Brookhaven".into(),
        start_date: start.into(),
        end_date: end.into(),
        description: description.into(),
    })
    .collect()
}
