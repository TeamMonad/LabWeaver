use super::*;
/// Requests of the containers and VMs actually running in a course's student
/// projects. Stopped resources do not count against a course pool.
pub async fn running_in_course(
    pool: &PgPool,
    course: Option<Uuid>,
) -> Result<Quantities, Error> {
    let Some(course) = course else {
        return Ok(Quantities::default());
    };
    let rows = sqlx::query(
        "SELECT kind,plan,spec FROM resource.resource_locations WHERE course_id=$1 AND lifecycle='ready'",
    ).bind(course).fetch_all(pool).await?;
    let mut total = Quantities::default();
    for row in rows {
        let plan: Value = row.try_get("plan")?;
        let spec: Value = row.try_get("spec")?;
        if row.try_get::<&str,_>("kind")? == "vm" {
            total.vm_count += 1;
            total.cpu_milli += spec["cpu"].as_i64().unwrap_or_default() * 1000;
            total.memory_bytes += memory_bytes(spec["memory"].as_str().unwrap_or_default())?;
            total.storage_gib += spec["systemDiskGiB"].as_i64().unwrap_or_default();
            total.gpu += spec["gpu"]["count"].as_i64().unwrap_or_default();
        } else {
            let profile = &plan["profile"];
            total.cpu_milli += cpu_milli(profile["cpu"].as_str().unwrap_or_default())?;
            total.memory_bytes += memory_bytes(profile["memory"].as_str().unwrap_or_default())?;
            total.storage_gib += profile["disk_gib"].as_i64().unwrap_or_default();
            total.gpu += profile["gpu"]["count"].as_i64().unwrap_or_default();
        }
    }
    Ok(total)
}

fn reservation_default_offset() -> UtcOffset {
    UtcOffset::from_hms(8, 0, 0).unwrap_or(UtcOffset::UTC)
}

/// The wall-clock offset of a reservation's `timezone`. Only the two values the
/// platform writes are understood; anything else is treated as the platform's
/// Asia/Shanghai default and reported once, so a bad row cannot disable a hold.
pub fn reservation_offset(timezone: &str) -> UtcOffset {
    match timezone {
        "UTC" => UtcOffset::UTC,
        "Asia/Shanghai" => reservation_default_offset(),
        other => {
            static WARN: Once = Once::new();
            WARN.call_once(|| {
                tracing::warn!(
                    event = "resource.reservation.timezone_unsupported",
                    timezone = other
                );
            });
            reservation_default_offset()
        }
    }
}

fn wall_seconds(value: Time) -> i64 {
    i64::from(value.hour()) * 3600 + i64::from(value.minute()) * 60 + i64::from(value.second())
}

/// Whether `local` falls inside a recurring window selected by `weekday_mask`
/// (bit 0 Monday … bit 6 Sunday), widened by `lead_seconds` before `start`.
/// `end` is exclusive; windows never cross midnight because the schema requires
/// `end > start`, though a wide lead can begin on the previous day.
#[must_use]
pub fn window_active(
    weekday_mask: i32,
    start: Time,
    end: Time,
    local: OffsetDateTime,
    lead_seconds: i64,
) -> bool {
    let today = i64::from(local.weekday().number_days_from_monday());
    let next = (today + 1) % 7;
    let now = wall_seconds(local.time());
    let start = wall_seconds(start);
    let end = wall_seconds(end);
    let lead = start - lead_seconds;
    let selected = |day: i64| weekday_mask & (1_i32 << day) != 0;
    if lead >= 0 {
        selected(today) && now >= lead && now < end
    } else {
        // The lead begins yesterday, before midnight; the window itself is
        // tomorrow, so yesterday's hold belongs to tomorrow's weekday bit.
        (selected(next) && now >= lead + 86_400) || (selected(today) && now < end)
    }
}

/// Whether a course-created resource start at `at` falls inside one of the
/// course's approved reservation windows. A resource with no course never does.
pub(crate) async fn in_course_window(
    tx: &mut Transaction<'_, Postgres>,
    course_id: Uuid,
    workspace: Uuid,
    at: OffsetDateTime,
) -> Result<bool, Error> {
    let rows = sqlx::query(
        "SELECT r.weekday_mask,r.start_time,r.end_time,r.timezone FROM resource.reservations r
         JOIN experiment.courses c ON c.id=r.course_id AND c.archived_at IS NULL
         JOIN workspace.classroom_origins w ON w.template_version_id=r.template_version_id
         WHERE r.course_id=$1 AND w.workspace_id=$2 AND r.status IN ('approved','active')",
    )
    .bind(course_id)
    .bind(workspace)
    .fetch_all(&mut **tx)
    .await?;
    for row in &rows {
        if window_active(
            row.try_get("weekday_mask")?,
            row.try_get("start_time")?,
            row.try_get("end_time")?,
            at.to_offset(reservation_offset(
                row.try_get::<String, _>("timezone")?.as_str(),
            )),
            0,
        ) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) async fn course_concurrency_cap(
    tx: &mut Transaction<'_, Postgres>,
    course: Uuid,
) -> Result<i32, Error> {
    Ok(sqlx::query_scalar("SELECT concurrency_cap FROM experiment.courses WHERE id=$1")
        .bind(course).fetch_one(&mut **tx).await?)
}

#[cfg(test)]
mod ceiling_tests {
    use super::{PoolKind, Quantities, account_scope, pool_account, raised_ceiling};
    use http::StatusCode;
    use uuid::Uuid;

    #[test]
    fn an_orphaned_organization_cannot_bind_a_platform_project() {
        assert_eq!(account_scope(PoolKind::Organization, None).unwrap_err().status, StatusCode::BAD_REQUEST);
        assert_eq!(account_scope(PoolKind::Platform, None).unwrap(), None);
        let owner = Some(Uuid::from_u128(1));
        assert_eq!(account_scope(PoolKind::Organization, owner).unwrap(), owner);
    }

    #[test]
    fn quota_only_patch_preserves_all_bindings_and_courses_reject_reassignment() {
        let current = Some(Uuid::from_u128(1));
        let other = Some(Uuid::from_u128(2));
        for kind in [PoolKind::Organization, PoolKind::Platform, PoolKind::Course] {
            assert_eq!(pool_account(kind, current, None).unwrap(), current);
            if kind == PoolKind::Course {
                for patch in [Some(None), Some(other)] {
                    let error = pool_account(kind, current, patch).unwrap_err();
                    assert_eq!(error.status, StatusCode::BAD_REQUEST);
                    assert_eq!(error.code, "invalid_argument");
                }
            } else {
                assert_eq!(pool_account(kind, current, Some(None)).unwrap(), None);
                assert_eq!(pool_account(kind, current, Some(other)).unwrap(), other);
            }
        }
    }

    fn quantities(cpu: &str, memory: &str, storage: i64, gpu: &str, vm: i64) -> Quantities {
        Quantities::parse(cpu, memory, storage, gpu, vm).unwrap_or_else(|error| panic!("{error}"))
    }

    #[test]
    fn an_organization_ceiling_can_be_raised_inside_the_parent_remaining_capacity() {
        // The organization pool is fully allocated against its own ceiling; a grant
        // raises the ceiling itself, so only the parent has to have room.
        let current = quantities("4", "8Gi", 50, "0", 1);
        let delta = quantities("4", "8Gi", 50, "0", 1);
        let parent_ceiling = quantities("8", "16Gi", 100, "0", 2);
        let parent_allocated = quantities("4", "8Gi", 50, "0", 1);
        let raised = raised_ceiling(&current, &delta, Some((&parent_ceiling, &parent_allocated)))
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(raised, quantities("8", "16Gi", 100, "0", 2));
    }

    #[test]
    fn a_raise_beyond_the_parent_remaining_capacity_is_refused() {
        let current = quantities("4", "8Gi", 50, "0", 1);
        let delta = quantities("4", "8Gi", 50, "0", 1);
        let parent_ceiling = quantities("7", "16Gi", 100, "0", 2);
        let parent_allocated = quantities("4", "8Gi", 50, "0", 1);
        let error = raised_ceiling(&current, &delta, Some((&parent_ceiling, &parent_allocated)))
            .err()
            .unwrap_or_else(|| panic!("the raise must be refused"));
        assert_eq!(error.status, StatusCode::CONFLICT);
        assert_eq!(error.code, "organization_pool_exhausted");
    }
}

#[cfg(test)]
mod reservation_window_tests {
    use super::window_active;
    use time::{Date, Month, OffsetDateTime, Time};

    fn monday(hour: u8, minute: u8) -> OffsetDateTime {
        Date::from_calendar_date(2026, Month::December, 7)
            .unwrap()
            .with_hms(hour, minute, 0)
            .unwrap()
            .assume_utc()
    }

    fn sunday(hour: u8, minute: u8) -> OffsetDateTime {
        Date::from_calendar_date(2026, Month::December, 6)
            .unwrap()
            .with_hms(hour, minute, 0)
            .unwrap()
            .assume_utc()
    }

    #[test]
    fn window_uses_monday_first_bits_and_excludes_the_end() {
        let start = Time::from_hms(9, 0, 0).unwrap();
        let end = Time::from_hms(11, 0, 0).unwrap();
        assert!(window_active(1 << 0, start, end, monday(9, 0), 0));
        assert!(window_active(1 << 0, start, end, monday(10, 59), 0));
        assert!(!window_active(1 << 0, start, end, monday(11, 0), 0));
        assert!(!window_active(1 << 1, start, end, monday(9, 30), 0));
    }

    #[test]
    fn lead_crossing_midnight_belongs_to_the_next_day() {
        let start = Time::from_hms(0, 5, 0).unwrap();
        let end = Time::from_hms(2, 0, 0).unwrap();
        assert!(window_active(1 << 0, start, end, sunday(23, 55), 600));
        assert!(!window_active(1 << 0, start, end, sunday(23, 54), 600));
        assert!(window_active(1 << 0, start, end, monday(0, 4), 600));
        assert!(!window_active(1 << 0, start, end, monday(2, 0), 600));
        // Sunday's own window must not hold on Sunday night; its lead is Saturday.
        assert!(!window_active(1 << 6, start, end, sunday(23, 55), 600));
    }
}
