use crate::models::{CoverLetter, Cv, Pipeline};
use serde_json::Value;

const SYSTEM_PROMPT: &str = include_str!("prompts/apply.md");

pub fn system_prompt() -> &'static str {
    SYSTEM_PROMPT.trim()
}

pub fn split_name(full_name: &str) -> (String, String) {
    let mut words: Vec<&str> = full_name.split_whitespace().collect();

    match words.len() {
        0 => (String::new(), String::new()),
        1 => (words[0].to_string(), String::new()),
        _ => {
            let last = words.pop().unwrap_or_default().to_string();
            (words.join(" "), last)
        }
    }
}

pub fn cover_letter_text(letter: &CoverLetter) -> String {
    let content = &letter.content.0;
    let mut sections = Vec::new();

    push_section(&mut sections, &content.greeting);
    push_section(&mut sections, &content.opening);

    let highlights = content
        .highlights
        .iter()
        .map(|highlight| plain_text(highlight))
        .filter(|highlight| !highlight.is_empty())
        .map(|highlight| format!("- {highlight}"))
        .collect::<Vec<_>>();
    if !highlights.is_empty() {
        sections.push(highlights.join("\n"));
    }

    for paragraph in &content.body {
        push_section(&mut sections, paragraph);
    }
    push_section(&mut sections, &content.closing);

    sections.join("\n\n")
}

pub fn cv_text(cv: &Cv) -> String {
    let mut sections = Vec::new();

    push_section(&mut sections, &cv.full_name);
    push_section(&mut sections, &cv.role);

    let contact = [cv.location.as_str(), cv.linkedin_url.as_str(), cv.github_url.as_str()]
        .into_iter()
        .map(plain_text)
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>();
    if !contact.is_empty() {
        sections.push(contact.join("\n"));
    }

    push_section(&mut sections, &cv.summary);

    let experience = cv
        .work_history
        .0
        .iter()
        .map(|job| {
            let dates = match job.end_date.as_deref().filter(|end| !end.trim().is_empty()) {
                Some(end) => format!("{} - {end}", job.start_date),
                None => job.start_date.clone(),
            };
            let heading = format!("{} - {} ({dates})", plain_text(&job.position), plain_text(&job.company));
            let bullets = job
                .bullets
                .iter()
                .map(|bullet| format!("- {}", plain_text(bullet)))
                .collect::<Vec<_>>();

            std::iter::once(heading).chain(bullets).collect::<Vec<_>>().join("\n")
        })
        .collect::<Vec<_>>();
    if !experience.is_empty() {
        sections.push(format!("EXPERIENCE\n\n{}", experience.join("\n\n")));
    }

    let skills = cv
        .skills
        .0
        .iter()
        .filter_map(|group| {
            let items = group
                .items
                .iter()
                .map(|item| plain_text(item))
                .filter(|item| !item.is_empty())
                .collect::<Vec<_>>();

            (!items.is_empty()).then(|| format!("{}: {}", plain_text(&group.title), items.join(", ")))
        })
        .collect::<Vec<_>>();
    if !skills.is_empty() {
        sections.push(format!("SKILLS\n\n{}", skills.join("\n")));
    }

    let projects = cv
        .projects
        .0
        .iter()
        .map(|project| {
            let url = match project.url.trim() {
                "" => String::new(),
                url => format!(" ({url})"),
            };

            format!(
                "{}: {}{url}",
                plain_text(&project.name),
                plain_text(&project.description)
            )
        })
        .collect::<Vec<_>>();
    if !projects.is_empty() {
        sections.push(format!("PROJECTS\n\n{}", projects.join("\n")));
    }

    let education = cv
        .education
        .0
        .iter()
        .map(|entry| {
            let mut school = plain_text(&entry.institution);
            let location = plain_text(&entry.location);
            if !location.is_empty() {
                school.push_str(&format!(" - {location}"));
            }
            let mut lines = vec![format!("{school} ({}-{})", entry.start_date, entry.end_date)];
            push_section(&mut lines, &entry.description);
            lines.join("\n")
        })
        .collect::<Vec<_>>();
    if !education.is_empty() {
        sections.push(format!("EDUCATION\n\n{}", education.join("\n\n")));
    }

    let certificates = cv
        .certificates
        .0
        .iter()
        .map(|certificate| {
            let url = match certificate.url.trim() {
                "" => String::new(),
                url => format!(" ({url})"),
            };

            format!("{}{url}", plain_text(&certificate.name))
        })
        .collect::<Vec<_>>();
    if !certificates.is_empty() {
        sections.push(format!("CERTIFICATES\n\n{}", certificates.join("\n")));
    }

    sections.join("\n\n")
}

pub fn user_prompt(email: &str, phone: &str, pipeline: &Pipeline, cv: &Cv, letter: Option<&CoverLetter>) -> String {
    let (first_name, last_name) = split_name(&cv.full_name);
    let applicant = [
        ("first_name", first_name.as_str()),
        ("last_name", last_name.as_str()),
        ("email", email),
        ("phone", phone),
        ("location", cv.location.as_str()),
        ("linkedin", cv.linkedin_url.as_str()),
        ("github", cv.github_url.as_str()),
    ]
    .into_iter()
    .filter(|(_, value)| !value.trim().is_empty())
    .map(|(key, value)| format!("{key}: {value}"))
    .collect::<Vec<_>>()
    .join("\n");
    let mut data = serde_json::json!(cv);
    if let Some(fields) = data.as_object_mut() {
        fields.retain(|key, value| !matches!(key.as_str(), "profile_name" | "base_cv_id") && retain_cv_value(value));
    }
    let cv_json = serde_json::to_string_pretty(&data).unwrap_or_else(|_| "{}".into());
    let letter = letter.map(cover_letter_text).unwrap_or_else(|| "none".into());
    let job_json = job_prompt_json(pipeline);

    format!(
        "APPLICANT\n{applicant}\n\nCANDIDATE CV (JSON):\n{cv_json}\n\nCOVER LETTER:\n{letter}\n\nJOB (JSON):\n{job_json}"
    )
}

fn retain_cv_value(value: &mut Value) -> bool {
    match value {
        Value::Object(fields) => {
            let skill_group = fields.contains_key("items");
            // A null end date means the applicant still holds this job.
            fields.retain(|key, value| (key == "end_date" && value.is_null()) || retain_cv_value(value));
            !fields.is_empty() && (!skill_group || fields.contains_key("items"))
        }
        Value::Array(items) => {
            items.retain_mut(retain_cv_value);
            !items.is_empty()
        }
        Value::String(text) => !text.trim().is_empty() && (!text.contains(['<', '&']) || !plain_text(text).is_empty()),
        Value::Null => false,
        Value::Bool(_) | Value::Number(_) => true,
    }
}

fn job_prompt_json(pipeline: &Pipeline) -> String {
    let mut job: serde_json::Value = serde_json::from_str(&crate::support::pipelines::prompt_json(pipeline))
        .unwrap_or_else(|_| serde_json::json!({}));

    if let Some(object) = job.as_object_mut() {
        object.remove("apply_url");
    }

    serde_json::to_string_pretty(&job).unwrap_or_else(|_| "{}".into())
}

fn push_section(sections: &mut Vec<String>, value: &str) {
    let value = plain_text(value);

    if !value.is_empty() {
        sections.push(value);
    }
}

fn plain_text(value: &str) -> String {
    let html = replace_br(value);
    let fragment = scraper::Html::parse_fragment(&html);

    fragment.root_element().text().collect::<String>().trim().to_string()
}

fn replace_br(value: &str) -> String {
    let lower = value.to_ascii_lowercase();
    let mut output = String::with_capacity(value.len());
    let mut start = 0;

    while let Some(offset) = lower[start..].find("<br>") {
        let index = start + offset;
        output.push_str(&value[start..index]);
        output.push('\n');
        start = index + 4;
    }
    output.push_str(&value[start..]);

    output
}
