use super::*;
pub(super) async fn apply_course(
    tx: &mut Transaction<'_, Postgres>,
    a: &Actor,
    action: &str,
    id: Uuid,
    parent: Uuid,
    b: &Value,
) -> Result<Applied, Error> {
    match action {
        "experimentCopyCourse" => {
            let b: CopyCourse = parse(b)?;
            let source = sqlx::query(
                "SELECT name,billing_project_id,organization_id,term,concurrency_cap,group_min,group_max FROM experiment.courses WHERE id=$1",
            )
            .bind(parent)
            .fetch_one(&mut **tx)
            .await?;
            let name = b.name.unwrap_or_else(|| {
                format!(
                    "{} (copy)",
                    source.try_get::<String, _>("name").unwrap_or_default()
                )
            });
            validation::text(&name, 200)?;
            let billing: Uuid = source.try_get("billing_project_id")?;
            sqlx::query(
                "INSERT INTO experiment.courses(id,name,billing_project_id,organization_id,term,concurrency_cap,group_min,group_max) VALUES($1,$2,$3,$4,$5,$6,$7,$8)",
            )
            .bind(id)
            .bind(&name)
            .bind(billing)
            .bind(source.try_get::<Option<Uuid>, _>("organization_id")?)
            .bind(
                b.term
                    .or_else(|| source.try_get::<Option<String>, _>("term").ok().flatten()),
            )
            .bind(source.try_get::<i32, _>("concurrency_cap")?)
            .bind(source.try_get::<Option<i32>, _>("group_min")?)
            .bind(source.try_get::<Option<i32>, _>("group_max")?)
            .execute(&mut **tx)
            .await?;
            sqlx::query("INSERT INTO experiment.course_memberships(id,course_id,issuer,subject_id,role) VALUES($1,$2,$3,$4,'teacher')")
                .bind(Uuid::now_v7())
                .bind(id)
                .bind(&a.issuer)
                .bind(&a.subject)
                .execute(&mut **tx)
                .await?;
            let sections = sqlx::query("SELECT name FROM experiment.sections WHERE course_id=$1")
                .bind(parent)
                .fetch_all(&mut **tx)
                .await?;
            for section in sections {
                sqlx::query("INSERT INTO experiment.sections(id,course_id,name) VALUES($1,$2,$3)")
                    .bind(Uuid::now_v7())
                    .bind(id)
                    .bind(section.try_get::<String, _>("name")?)
                    .execute(&mut **tx)
                    .await?;
            }
            let labs = sqlx::query(
                "SELECT id,project_id,title FROM experiment.labs WHERE course_id=$1 ORDER BY created_at,id",
            )
            .bind(parent)
            .fetch_all(&mut **tx)
            .await?;
            for lab in labs {
                let source_lab: Uuid = lab.try_get("id")?;
                let new_lab = Uuid::now_v7();
                sqlx::query(
                    "INSERT INTO experiment.labs(id,course_id,project_id,title) VALUES($1,$2,$3,$4)",
                )
                .bind(new_lab)
                .bind(id)
                .bind(lab.try_get::<Uuid, _>("project_id")?)
                .bind(lab.try_get::<String, _>("title")?)
                .execute(&mut **tx)
                .await?;
                let releases = sqlx::query(
                    "SELECT version,snapshot,rubric,grade_visibility,eval_limit,grader_template,routing_approved FROM experiment.releases WHERE lab_id=$1 ORDER BY version,id",
                )
                .bind(source_lab)
                .fetch_all(&mut **tx)
                .await?;
                for release in releases {
                    sqlx::query(
                        "INSERT INTO experiment.releases(id,lab_id,version,snapshot,rubric,grade_visibility,eval_limit,grader_template,routing_approved) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)",
                    )
                    .bind(Uuid::now_v7())
                    .bind(new_lab)
                    .bind(release.try_get::<i64, _>("version")?)
                    .bind(release.try_get::<Value, _>("snapshot")?)
                    .bind(release.try_get::<Option<Value>, _>("rubric")?)
                    .bind(release.try_get::<String, _>("grade_visibility")?)
                    .bind(release.try_get::<i32, _>("eval_limit")?)
                    .bind(release.try_get::<Option<String>, _>("grader_template")?)
                    .bind(release.try_get::<bool, _>("routing_approved")?)
                    .execute(&mut **tx)
                    .await?;
                }
            }
            Ok(immediate(id, Some(billing), inserted(tx, "courses", id).await?))
        }
        "experimentArchiveCourse" => {
            sqlx::query("SELECT id FROM experiment.courses WHERE id=$1 FOR UPDATE")
                .bind(parent)
                .execute(&mut **tx)
                .await?;
            sqlx::query(
                "UPDATE experiment.courses SET archived_at=COALESCE(archived_at,now()) WHERE id=$1",
            )
            .bind(parent)
            .execute(&mut **tx)
            .await?;
            let projects: Vec<Uuid> = sqlx::query_scalar(
                "SELECT DISTINCT a.project_id FROM experiment.assignments a JOIN experiment.releases r ON r.id=a.release_id JOIN experiment.labs l ON l.id=r.lab_id WHERE l.course_id=$1 AND NOT a.preview",
            )
            .bind(parent)
            .fetch_all(&mut **tx)
            .await?;
            if !projects.is_empty() {
                let op = Uuid::now_v7();
                let billing: Option<Uuid> =
                    sqlx::query_scalar("SELECT billing_project_id FROM experiment.courses WHERE id=$1")
                        .bind(parent)
                        .fetch_one(&mut **tx)
                        .await?;
                sqlx::query("INSERT INTO experiment.operations(operation_id,project_id,actor,actor_issuer,client_id,object_id,action,status,scope,billing_project_id,sync_pending) VALUES($1,NULL,$2,$3,$4,$5,'experimentArchiveCleanup','accepted',$6,$7,false)")
                    .bind(op)
                    .bind(&a.subject)
                    .bind(&a.issuer)
                    .bind(&a.client_id)
                    .bind(parent)
                    .bind(json!(a.scope()))
                    .bind(billing)
                    .execute(&mut **tx)
                    .await?;
                sqlx::query("INSERT INTO experiment.commands(operation_id,kind,object_id,payload) VALUES($1,'archive',$2,$3)")
                    .bind(op)
                    .bind(parent)
                    .bind(json!({"courseId":parent,"projects":projects}))
                    .execute(&mut **tx)
                    .await?;
                persistence::wake::notify_tx(tx, "lw_experiment").await;
            }
            Ok(immediate(parent, None, inserted(tx, "courses", parent).await?))
        }
        "experimentImportRoster" => {
            let payload: RosterPayload = parse(b)?;
            let rows = roster_rows(&payload.csv)?;
            let mut directory = std::collections::BTreeMap::new();
            for entry in payload.directory {
                directory.insert(entry.username.to_lowercase(), entry);
            }
            let mut imported = 0_u32;
            let mut pending = 0_u32;
            let mut section_names = std::collections::BTreeSet::new();
            // Deduplicate by unique conflict keys (last row wins, matching sequential upsert)
            // so bulk UNNEST upserts never trigger PostgreSQL 21000 duplicate-row conflict.
            struct MatchedRow {
                issuer: String,
                subject_id: String,
                student_number: String,
                name: String,
                role: String,
                section: Option<String>,
            }
            struct PendingRow {
                student_number: String,
                name: String,
                role: String,
                section: Option<String>,
            }
            let mut matched_by_subject: std::collections::BTreeMap<(String, String), MatchedRow> =
                std::collections::BTreeMap::new();
            let mut matched_student_numbers: std::collections::BTreeSet<String> =
                std::collections::BTreeSet::new();
            let mut pending_by_number: std::collections::BTreeMap<String, PendingRow> =
                std::collections::BTreeMap::new();
            for row in rows {
                if let Some(entry) = directory.get(&row.student_number.to_lowercase()) {
                    if row.role == "teacher" && row.section.is_some() {
                        return Err(Error::invalid(
                            "Only assistants may be assigned multiple sections; teachers manage the course",
                        ));
                    }
                    let name = if row.name.is_empty() {
                        entry.name.clone()
                    } else {
                        row.name.clone()
                    };
                    if let Some(section) = &row.section {
                        section_names.insert(section.clone());
                    }
                    matched_student_numbers.insert(row.student_number.to_lowercase());
                    matched_by_subject.insert(
                        (entry.issuer.clone(), entry.subject_id.clone()),
                        MatchedRow {
                            issuer: entry.issuer.clone(),
                            subject_id: entry.subject_id.clone(),
                            student_number: row.student_number,
                            name,
                            role: row.role,
                            section: row.section,
                        },
                    );
                    imported += 1;
                } else {
                    pending_by_number.insert(
                        row.student_number.clone(),
                        PendingRow {
                            student_number: row.student_number,
                            name: row.name,
                            role: row.role,
                            section: row.section,
                        },
                    );
                    pending += 1;
                }
            }
            let mut section_ids: std::collections::BTreeMap<String, Uuid> =
                std::collections::BTreeMap::new();
            for name in &section_names {
                if let Some(id) = enrollment::section_for(tx, parent, Some(name.as_str())).await? {
                    section_ids.insert(name.clone(), id);
                }
            }
            if !matched_by_subject.is_empty() {
                let matched: Vec<MatchedRow> = matched_by_subject.into_values().collect();
                let n = matched.len();
                let mut r_ids = Vec::with_capacity(n);
                let mut m_ids = Vec::with_capacity(n);
                let mut issuers = Vec::with_capacity(n);
                let mut subjects = Vec::with_capacity(n);
                let mut numbers = Vec::with_capacity(n);
                let mut names = Vec::with_capacity(n);
                let mut roles = Vec::with_capacity(n);
                let mut sections: Vec<Option<&str>> = Vec::with_capacity(n);
                let mut non_student_issuers = Vec::new();
                let mut non_student_subjects = Vec::new();
                let mut member_sec_ids = Vec::new();
                let mut member_issuers = Vec::new();
                let mut member_subjects = Vec::new();
                let mut asst_sec_ids = Vec::new();
                let mut asst_issuers = Vec::new();
                let mut asst_subjects = Vec::new();
                for item in &matched {
                    r_ids.push(Uuid::now_v7());
                    m_ids.push(Uuid::now_v7());
                    issuers.push(item.issuer.as_str());
                    subjects.push(item.subject_id.as_str());
                    numbers.push(item.student_number.as_str());
                    names.push(item.name.as_str());
                    roles.push(item.role.as_str());
                    sections.push(item.section.as_deref());
                    if item.role != "student" {
                        non_student_issuers.push(item.issuer.as_str());
                        non_student_subjects.push(item.subject_id.as_str());
                    }
                    if let Some(sec_id) =
                        item.section.as_deref().and_then(|s| section_ids.get(s)).copied()
                    {
                        if item.role == "assistant" {
                            asst_sec_ids.push(sec_id);
                            asst_issuers.push(item.issuer.as_str());
                            asst_subjects.push(item.subject_id.as_str());
                        } else {
                            member_sec_ids.push(sec_id);
                            member_issuers.push(item.issuer.as_str());
                            member_subjects.push(item.subject_id.as_str());
                        }
                    }
                }
                sqlx::query(
                    "INSERT INTO experiment.roster(id,course_id,issuer,subject_id,student_number,name,section) \
                     SELECT r.id,$1,r.issuer,r.subject_id,r.student_number,r.name,r.section \
                     FROM unnest($2::uuid[],$3::text[],$4::text[],$5::text[],$6::text[],$7::text[]) \
                     AS r(id,issuer,subject_id,student_number,name,section) \
                     ON CONFLICT(course_id,issuer,subject_id) \
                     DO UPDATE SET student_number=EXCLUDED.student_number,name=EXCLUDED.name,section=EXCLUDED.section,updated_at=now()",
                )
                .bind(parent)
                .bind(&r_ids)
                .bind(&issuers)
                .bind(&subjects)
                .bind(&numbers)
                .bind(&names)
                .bind(&sections)
                .execute(&mut **tx)
                .await?;
                let lower_numbers: Vec<String> = matched_student_numbers.into_iter().collect();
                sqlx::query(
                    "DELETE FROM experiment.pending_members WHERE course_id=$1 AND lower(student_number)=ANY($2::text[])",
                )
                .bind(parent)
                .bind(&lower_numbers)
                .execute(&mut **tx)
                .await?;
                sqlx::query(
                    "INSERT INTO experiment.course_memberships(id,course_id,issuer,subject_id,role) \
                     SELECT m.id,$1,m.issuer,m.subject_id,m.role \
                     FROM unnest($2::uuid[],$3::text[],$4::text[],$5::text[]) \
                     AS m(id,issuer,subject_id,role) \
                     ON CONFLICT(course_id,issuer,subject_id) DO UPDATE SET role=EXCLUDED.role",
                )
                .bind(parent)
                .bind(&m_ids)
                .bind(&issuers)
                .bind(&subjects)
                .bind(&roles)
                .execute(&mut **tx)
                .await?;
                sqlx::query(
                    "DELETE FROM experiment.section_members sm \
                     USING experiment.sections s, unnest($2::text[],$3::text[]) AS u(issuer,subject_id) \
                     WHERE sm.section_id=s.id AND s.course_id=$1 AND sm.issuer=u.issuer AND sm.subject_id=u.subject_id",
                )
                .bind(parent)
                .bind(&issuers)
                .bind(&subjects)
                .execute(&mut **tx)
                .await?;
                sqlx::query(
                    "DELETE FROM experiment.section_assistants sa \
                     USING experiment.sections s, unnest($2::text[],$3::text[]) AS u(issuer,subject_id) \
                     WHERE sa.section_id=s.id AND s.course_id=$1 AND sa.issuer=u.issuer AND sa.subject_id=u.subject_id",
                )
                .bind(parent)
                .bind(&issuers)
                .bind(&subjects)
                .execute(&mut **tx)
                .await?;
                if !non_student_issuers.is_empty() {
                    sqlx::query(
                        "DELETE FROM experiment.group_members gm \
                         USING experiment.groups g, unnest($2::text[],$3::text[]) AS u(issuer,subject_id) \
                         WHERE gm.group_id=g.id AND g.course_id=$1 AND gm.issuer=u.issuer AND gm.subject_id=u.subject_id",
                    )
                    .bind(parent)
                    .bind(&non_student_issuers)
                    .bind(&non_student_subjects)
                    .execute(&mut **tx)
                    .await?;
                }
                if !member_sec_ids.is_empty() {
                    sqlx::query(
                        "INSERT INTO experiment.section_members(section_id,issuer,subject_id) \
                         SELECT u.section_id,u.issuer,u.subject_id \
                         FROM unnest($1::uuid[],$2::text[],$3::text[]) AS u(section_id,issuer,subject_id)",
                    )
                    .bind(&member_sec_ids)
                    .bind(&member_issuers)
                    .bind(&member_subjects)
                    .execute(&mut **tx)
                    .await?;
                }
                if !asst_sec_ids.is_empty() {
                    sqlx::query(
                        "INSERT INTO experiment.section_assistants(section_id,issuer,subject_id) \
                         SELECT u.section_id,u.issuer,u.subject_id \
                         FROM unnest($1::uuid[],$2::text[],$3::text[]) AS u(section_id,issuer,subject_id)",
                    )
                    .bind(&asst_sec_ids)
                    .bind(&asst_issuers)
                    .bind(&asst_subjects)
                    .execute(&mut **tx)
                    .await?;
                }
            }
            if !pending_by_number.is_empty() {
                let pending_rows: Vec<PendingRow> = pending_by_number.into_values().collect();
                let n = pending_rows.len();
                let mut p_ids = Vec::with_capacity(n);
                let mut p_numbers = Vec::with_capacity(n);
                let mut p_names = Vec::with_capacity(n);
                let mut p_roles = Vec::with_capacity(n);
                let mut p_sections: Vec<Option<&str>> = Vec::with_capacity(n);
                for item in &pending_rows {
                    p_ids.push(Uuid::now_v7());
                    p_numbers.push(item.student_number.as_str());
                    p_names.push(item.name.as_str());
                    p_roles.push(item.role.as_str());
                    p_sections.push(item.section.as_deref());
                }
                sqlx::query(
                    "INSERT INTO experiment.pending_members(id,course_id,student_number,name,role,section) \
                     SELECT p.id,$1,p.student_number,p.name,p.role,p.section \
                     FROM unnest($2::uuid[],$3::text[],$4::text[],$5::text[],$6::text[]) \
                     AS p(id,student_number,name,role,section) \
                     ON CONFLICT(course_id,student_number) DO UPDATE SET name=EXCLUDED.name,role=EXCLUDED.role,section=EXCLUDED.section",
                )
                .bind(parent)
                .bind(&p_ids)
                .bind(&p_numbers)
                .bind(&p_names)
                .bind(&p_roles)
                .bind(&p_sections)
                .execute(&mut **tx)
                .await?;
            }
            Ok(immediate(
                parent,
                None,
                json!(RosterImportResult {
                    imported,
                    pending,
                    sections: u32::try_from(section_names.len()).unwrap_or(u32::MAX),
                }),
            ))
        }
        "experimentSetInvite" => {
            let b: SetInvite = parse(b)?;
            let current: Option<String> = sqlx::query_scalar(
                "SELECT invite_code_sha256 FROM experiment.courses WHERE id=$1 FOR UPDATE",
            )
            .bind(parent)
            .fetch_one(&mut **tx)
            .await?;
            let generate = b.enabled && (b.reset || current.is_none());
            let (plain, hash) = if generate {
                let code = new_invite_code();
                (
                    Some(code.clone()),
                    Some(persistence::Sha256Digest::of_bytes(code.as_bytes()).to_string()),
                )
            } else {
                (None, current)
            };
            sqlx::query("UPDATE experiment.courses SET invite_enabled=$2,invite_code_sha256=$3 WHERE id=$1")
                .bind(parent)
                .bind(b.enabled)
                .bind(&hash)
                .execute(&mut **tx)
                .await?;
            Ok(immediate(
                parent,
                None,
                json!(InviteState {
                    enabled: b.enabled,
                    has_code: hash.is_some(),
                    code: plain,
                }),
            ))
        }
        "experimentCreateSection" => {
            let b: CreateSection = parse(b)?;
            validation::text(&b.name, 120)?;
            let created = sqlx::query("INSERT INTO experiment.sections(id,course_id,name) VALUES($1,$2,$3)")
                .bind(id)
                .bind(parent)
                .bind(b.name.trim())
                .execute(&mut **tx)
                .await;
            if let Err(error) = created {
                if error
                    .as_database_error()
                    .is_some_and(sqlx::error::DatabaseError::is_unique_violation)
                {
                    return Err(Error::conflict("A section with this name already exists"));
                }
                return Err(error.into());
            }
            Ok(immediate(id, None, inserted(tx, "sections", id).await?))
        }
        _ => Err(Error::invalid("Unknown mutation")),
    }
}
