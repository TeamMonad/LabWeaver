use super::*;
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RosterPayload {
    pub(super) csv: String,
    #[serde(default)]
    pub(super) directory: Vec<RosterDirectoryEntry>,
}
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RosterDirectoryEntry {
    pub(super) username: String,
    pub(super) issuer: String,
    pub(super) subject_id: String,
    #[serde(default)]
    pub(super) name: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RosterRow {
    pub student_number: String,
    pub name: String,
    pub section: Option<String>,
    pub role: String,
}
/// Parse `studentNumber,name,section,role` rows. A header row is optional and both
/// the English role names and 学生/助教/教师 are accepted.
pub fn roster_rows(csv: &str) -> Result<Vec<RosterRow>, Error> {
    let invalid =
        |detail: &str| Error::new(http::StatusCode::BAD_REQUEST, "csv_invalid", detail);
    if csv.len() > 512 * 1024 {
        return Err(invalid("Roster CSV exceeds 512 KiB"));
    }
    let mut rows = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut header = true;
    for line in csv.trim_start_matches('\u{feff}').lines() {
        let fields = split_csv(line).ok_or_else(|| invalid("Unbalanced quotes in roster CSV"))?;
        if fields.iter().all(|field| field.trim().is_empty()) {
            continue;
        }
        if header {
            header = false;
            let head = fields[0].trim().to_lowercase();
            if ["studentnumber", "student_number", "student number", "学号"]
                .contains(&head.as_str())
            {
                continue;
            }
        }
        if fields.len() < 3 || fields.len() > 4 {
            return Err(invalid(
                "Each roster row needs studentNumber,name,section[,role]",
            ));
        }
        let student_number = fields[0].trim();
        if student_number.is_empty()
            || student_number.len() > 64
            || student_number.contains('\0')
        {
            return Err(invalid("Invalid student number"));
        }
        let name = fields[1].trim();
        if name.len() > 200 || name.contains('\0') {
            return Err(invalid("Invalid student name"));
        }
        let section = fields[2].trim();
        let section = if section.is_empty() {
            None
        } else {
            Some(section.to_owned())
        };
        if section.as_ref().is_some_and(|value| value.len() > 120) {
            return Err(invalid("Section name is too long"));
        }
        let role = match fields.get(3).map(|value| value.trim()).unwrap_or("student") {
            "" | "student" | "学生" => "student",
            "assistant" | "助教" => "assistant",
            "teacher" | "教师" => "teacher",
            _ => return Err(invalid("Role must be student, assistant or teacher")),
        };
        if role == "teacher" && section.is_some() {
            return Err(invalid("Teachers manage the whole course; leave section empty"));
        }
        if !seen.insert(student_number.to_lowercase()) {
            return Err(invalid("Duplicate student number"));
        }
        rows.push(RosterRow {
            student_number: student_number.to_owned(),
            name: name.to_owned(),
            section,
            role: role.to_owned(),
        });
        if rows.len() > 2000 {
            return Err(invalid("Roster exceeds 2000 students"));
        }
    }
    if rows.is_empty() {
        return Err(invalid("Roster CSV has no student rows"));
    }
    Ok(rows)
}
fn split_csv(line: &str) -> Option<Vec<String>> {
    let mut fields = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' if quoted && chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => fields.push(std::mem::take(&mut field)),
            ch => field.push(ch),
        }
    }
    if quoted {
        return None;
    }
    fields.push(field);
    Some(fields)
}
pub(super) fn new_invite_code() -> String {
    format!("{}{}", Uuid::now_v7().simple(), Uuid::now_v7().simple())
}
/// A deterministic label inside the platform's DNS rules: at most 63 lowercase
/// characters, no leading or trailing dash.
pub(super) fn dns_label(course: &str, key: &str) -> String {
    let base: String = course
        .chars()
        .flat_map(char::to_lowercase)
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect();
    let base = base.trim_matches('-');
    let mut label = format!("c-{}", &base[..base.len().min(30)]);
    label = label.trim_end_matches('-').to_owned();
    // Fold the whole identity key into the short DNS suffix.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in key.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let label = format!("{label}-{hash:016x}");
    label[..label.len().min(63)].trim_end_matches('-').to_owned()
}
pub(super) fn csv_field(value: &str) -> String {
    let prefix = if value.trim_start().starts_with(['=', '+', '-', '@']) { "'" } else { "" };
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{prefix}{}\"", value.replace('"', "\"\""))
    } else {
        format!("{prefix}{value}")
    }
}
impl Store {
    /// UTF-8 (with BOM) gradebook for one experiment of a course: the roster with
    /// each experiment's automatic score, the experiment's rubric items, the total,
    /// lateness and any extension. Every formula here is staff-visible only.
    pub async fn gradebook_csv(&self, actor: &Actor, experiment: Uuid) -> Result<String, Error> {
        let lab = sqlx::query("SELECT course_id FROM experiment.labs WHERE id=$1")
            .bind(experiment)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(Error::not_found)?;
        let course: Uuid = lab
            .try_get::<Option<Uuid>, _>("course_id")?
            .ok_or_else(|| Error::conflict("The gradebook export requires a course experiment"))?;
        let staff: bool = actor.admin
            || sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM experiment.course_memberships WHERE course_id=$1 AND issuer=$2 AND subject_id=$3
                  AND (role='teacher' OR (role='assistant' AND cardinality(experiment.member_sections($1,$2,$3))>0)))")
                .bind(course)
                .bind(&actor.issuer)
                .bind(&actor.subject)
                .fetch_one(&self.pool)
                .await?;
        if !staff {
            return Err(Error::forbidden());
        }
        let labs = sqlx::query(
            "SELECT id,title FROM experiment.labs WHERE course_id=$1 ORDER BY created_at,id",
        )
        .bind(course)
        .fetch_all(&self.pool)
        .await?;
        let titles = labs
            .iter()
            .map(|row| Ok((row.try_get::<Uuid, _>("id")?, row.try_get::<String, _>("title")?)))
            .collect::<Result<Vec<_>, sqlx::Error>>()?;
        let rubric: Vec<RubricItem> = sqlx::query_scalar::<_, Option<Value>>(
            "SELECT NULLIF(rubric,'null'::jsonb) FROM experiment.releases WHERE lab_id=$1 ORDER BY version DESC,id DESC LIMIT 1",
        )
        .bind(experiment)
        .fetch_optional(&self.pool)
        .await?
        .flatten()
        .map(serde_json::from_value)
        .transpose()?
        .unwrap_or_default();
        // Pick one attempt per student/lab first. Its adjustment, rubric and
        // lateness must all describe the same submission, including group work.
        let rows = sqlx::query(
            "WITH students AS (
                SELECT m.issuer,m.subject_id,COALESCE(ro.student_number,m.subject_id) AS student_number,
                       COALESCE(ro.name,'') AS student_name,COALESCE(ro.section,'') AS section
                FROM experiment.course_memberships m
                LEFT JOIN experiment.roster ro USING(course_id,issuer,subject_id)
                WHERE m.course_id=$1 AND m.role='student'
                  AND ($3 OR experiment.teaches($1,$4,$5,m.issuer,m.subject_id,NULL,false))
             ), latest AS (
                SELECT DISTINCT ON (m.issuer,m.subject_id,l.id) m.issuer,m.subject_id,l.id AS lab_id,
                       trim_scale((g.score->>'earned')::numeric)::text AS earned,g.attempt_id,s.late,x.due_at
                FROM experiment.labs l
                JOIN experiment.releases r ON r.lab_id=l.id
                JOIN experiment.assignments a ON a.release_id=r.id AND NOT a.preview
                LEFT JOIN experiment.group_members gm ON gm.group_id=a.group_id
                JOIN students m ON m.issuer=COALESCE(a.subject_issuer,gm.issuer)
                    AND m.subject_id=COALESCE(a.subject_id,gm.subject_id)
                JOIN experiment.latest_grades g ON g.assignment_id=a.id
                LEFT JOIN experiment.submissions s ON s.id=g.submission_id
                LEFT JOIN experiment.extensions x ON x.release_id=r.id AND
                    ((x.issuer=m.issuer AND x.subject_id=m.subject_id) OR x.group_id=a.group_id)
                WHERE l.course_id=$1
                  AND ($3 OR experiment.teaches($1,$4,$5,a.subject_issuer,a.subject_id,a.group_id,a.preview))
                ORDER BY m.issuer,m.subject_id,l.id,r.version DESC,a.created_at DESC,a.id DESC
             )
             SELECT m.student_number,m.student_name,m.section,
                    (SELECT jsonb_object_agg(g.lab_id,g.earned) FROM latest g
                     WHERE g.issuer=m.issuer AND g.subject_id=m.subject_id) AS scores,
                    manual.items,trim_scale(g.earned::numeric+COALESCE(manual.points,0))::text AS total,
                    COALESCE(g.late,false) AS late,g.due_at
             FROM students m LEFT JOIN latest g ON g.issuer=m.issuer AND g.subject_id=m.subject_id AND g.lab_id=$2
             CROSS JOIN LATERAL (SELECT jsonb_object_agg(rs.rubric_item_id,trim_scale(rs.score)::text) AS items,
                    sum(rs.score) AS points FROM experiment.rubric_scores rs WHERE rs.attempt_id=g.attempt_id) manual
             ORDER BY m.student_number,m.issuer,m.subject_id",
        )
        .bind(course)
        .bind(experiment)
        .bind(actor.admin)
        .bind(&actor.issuer)
        .bind(&actor.subject)
        .fetch_all(&self.pool)
        .await?;
        let mut csv = String::from('\u{feff}');
        let mut header = vec!["学号".to_owned(), "姓名".to_owned(), "班级".to_owned()];
        for (_, title) in &titles {
            header.push(format!("自动分:{title}"));
        }
        for item in &rubric {
            header.push(format!("评分项:{}", item.label));
        }
        header.extend(["总分".to_owned(), "迟交".to_owned(), "延期".to_owned()]);
        csv.push_str(
            &header
                .iter()
                .map(|field| csv_field(field))
                .collect::<Vec<_>>()
                .join(","),
        );
        csv.push_str("\r\n");
        let columns: Vec<_> = titles.iter().map(|(id, _)| id.to_string()).collect();
        for row in rows {
            let scores = row.try_get::<Option<Value>, _>("scores")?.unwrap_or_default();
            let manual = row.try_get::<Option<Value>, _>("items")?.unwrap_or_default();
            let due = row.try_get::<Option<time::OffsetDateTime>, _>("due_at")?
                .map(contracts::UtcTimestamp::from_utc).transpose().map_err(|_| crate::downstream())?;
            let mut fields = vec![
                row.try_get::<String, _>("student_number")?,
                row.try_get::<String, _>("student_name")?,
                row.try_get::<String, _>("section")?,
            ];
            fields.extend(columns.iter().map(|id| scores[id].as_str().unwrap_or("").to_owned()));
            fields.extend(rubric.iter().map(|item| manual[&item.id].as_str().unwrap_or("").to_owned()));
            fields.push(row.try_get::<Option<String>, _>("total")?.unwrap_or_default());
            fields.push(row.try_get::<bool, _>("late")?.to_string());
            fields.push(due.map(|value| value.to_string()).unwrap_or_default());
            csv.push_str(
                &fields
                    .iter()
                    .map(|field| csv_field(field))
                    .collect::<Vec<_>>()
                    .join(","),
            );
            csv.push_str("\r\n");
        }
        Ok(csv)
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn at(value: &str) -> time::OffsetDateTime {
        value.parse::<contracts::UtcTimestamp>().unwrap().get()
    }

    #[test]
    fn after_release_hides_scores_until_the_teacher_releases_them() {
        // Students: hidden before release, visible after, visible when immediate.
        assert!(!score_visible("after_release", false, false));
        assert!(score_visible("after_release", true, false));
        assert!(score_visible("immediate", false, false));
        // Course staff always see the score.
        assert!(score_visible("after_release", false, true));
    }

    #[test]
    fn eval_limit_counts_student_attempts_and_never_staff_regrades() {
        assert!(evaluation_admitted(0, 1000, false), "0 means unlimited");
        assert!(evaluation_admitted(2, 1, false));
        assert!(!evaluation_admitted(2, 2, false));
        assert!(!evaluation_admitted(1, 1, false));
        assert!(evaluation_admitted(1, 1000, true), "staff regrades are free");
    }

    #[test]
    fn force_upgrade_needs_a_full_day_of_notice() {
        let now = at("2026-01-01T00:00:00.000Z");
        assert!(upgrade_horizon(now, at("2026-01-02T00:00:00.000Z")));
        assert!(!upgrade_horizon(now, at("2026-01-01T23:59:59.999Z")));
    }

    #[test]
    fn roster_csv_accepts_a_header_quotes_and_both_role_spellings() {
        let rows = roster_rows(
            "学号,姓名,班级,角色\n2024001,张三,1班,学生\n2024002,\"李,四\",2班,助教\n2024003,王五,,\n",
        )
        .unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].role, "student");
        assert_eq!(rows[0].section.as_deref(), Some("1班"));
        assert_eq!(rows[1].name, "李,四");
        assert_eq!(rows[1].role, "assistant");
        assert_eq!(rows[2].section, None);
        assert_eq!(rows[2].role, "student");
        assert!(roster_rows("2024001,a,1班\n2024001,b,1班\n").is_err());
        assert!(roster_rows("2024001,a,1班,校长\n").is_err());
        assert!(roster_rows("2024001,a\n").is_err());
    }

    #[test]
    fn project_dns_labels_are_deterministic_and_platform_safe() {
        let label = dns_label("Algorithms & Data  Structures", "issuer:abc-123");
        assert_eq!(
            label,
            dns_label("Algorithms & Data  Structures", "issuer:abc-123")
        );
        assert_ne!(
            dns_label("Algorithms & Data  Structures", "issuer:subject-a"),
            dns_label("Algorithms & Data  Structures", "issuer:subject-b"),
            "students of one issuer must not share a project label"
        );
        assert!(label.len() <= 63);
        assert!(label
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'));
        assert!(!label.starts_with('-') && !label.ends_with('-'));
    }
}
