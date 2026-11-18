//! Named egress policies (M3.6): validation, member/admin API and worker loading.
//!
//! Policies are administrator-owned and identified by name. A PATCH requires
//! `If-Match: <revision>` and bumps the revision; the worker then recompiles every
//! live resource whose recorded `egress_policy_revision` is older.
use crate::{
    Error,
    api::{ApiState, MutationJson},
    identity::Actor,
    network::{self, ClusterNetworkFacts, EgressDefinition},
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use contracts::resource::{
    CreateEgressPolicy, EgressMode, EgressPolicy, EgressPolicyList, EgressPolicySummary,
    EgressPolicySummaryList, EgressRule, UpdateEgressPolicy,
};
use sqlx::{PgPool, Row, postgres::PgRow};
use std::{net::Ipv4Addr, sync::Arc};
use uuid::Uuid;

const MAX_RULES: usize = 64;
const MAX_PORTS: usize = 64;
/// `$1` NULL lists every policy; otherwise only that name.
async fn policies(pool: &PgPool, name: Option<&str>) -> Result<Vec<EgressPolicy>, Error> {
    sqlx::query("SELECT p.*,(SELECT count(*) FROM resource.resource_locations l WHERE l.egress_policy=p.name AND l.lifecycle<>'deleted') AS affected FROM resource.egress_policies p WHERE ($1::text IS NULL OR p.name=$1) ORDER BY p.name")
        .bind(name)
        .fetch_all(pool)
        .await?
        .iter()
        .map(policy)
        .collect()
}

fn check_ports(values: &[u16]) -> Result<(), Error> {
    if values.len() > MAX_PORTS || values.contains(&0) {
        return Err(Error::invalid("ports must be 1-65535, at most 64"));
    }
    Ok(())
}
fn valid_fqdn(name: &str) -> bool {
    let host = name.strip_prefix("*.").unwrap_or(name);
    !host.is_empty()
        && host.len() <= 253
        && host.contains('.')
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}
fn parse_v4(cidr: &str) -> Option<(u32, u8)> {
    let (ip, prefix) = cidr.split_once('/')?;
    let ip: Ipv4Addr = ip.parse().ok()?;
    let prefix = prefix.parse::<u8>().ok().filter(|p| *p <= 32)?;
    Some((u32::from(ip), prefix))
}
const fn mask(prefix: u8) -> u32 {
    if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    }
}
const fn overlaps(a: (u32, u8), b: (u32, u8)) -> bool {
    let m = mask(if a.1 < b.1 { a.1 } else { b.1 });
    a.0 & m == b.0 & m
}

/// Policy content rules. Allowlist CIDRs must be canonical public IPv4 networks
/// outside every platform exclusion (`cidr_excluded`); IPv6 stays default-denied.
pub fn validate(
    mode: EgressMode,
    tcp_ports: &[u16],
    rules: &[EgressRule],
    facts: &ClusterNetworkFacts,
) -> Result<(), Error> {
    match mode {
        EgressMode::Public => {
            if tcp_ports.is_empty() || !rules.is_empty() {
                return Err(Error::invalid("public policies need tcpPorts and no rules"));
            }
            check_ports(tcp_ports)
        }
        EgressMode::None => {
            if tcp_ports.is_empty() && rules.is_empty() {
                Ok(())
            } else {
                Err(Error::invalid("none policies have no ports or rules"))
            }
        }
        EgressMode::Allowlist => {
            if !tcp_ports.is_empty() || rules.is_empty() || rules.len() > MAX_RULES {
                return Err(Error::invalid(
                    "allowlist policies need 1-64 rules with per-rule ports",
                ));
            }
            let excluded: Vec<(u32, u8)> = network::excluded_cidrs(facts)?
                .iter()
                .filter_map(|cidr| parse_v4(cidr))
                .collect();
            for (index, rule) in rules.iter().enumerate() {
                if rule.ports.is_empty() {
                    return Err(Error::invalid("every rule needs ports"));
                }
                check_ports(&rule.ports)?;
                match (&rule.fqdn, &rule.cidr) {
                    (Some(name), None) if valid_fqdn(name) => {}
                    (Some(_), None) => {
                        return Err(Error::invalid("fqdn must be a lowercase DNS name"));
                    }
                    (None, Some(cidr)) => {
                        let network = parse_v4(cidr)
                            .filter(|(addr, prefix)| addr & mask(*prefix) == *addr)
                            .ok_or_else(|| {
                                Error::invalid("cidr must be a canonical IPv4 network")
                            })?;
                        if excluded.iter().any(|range| overlaps(*range, network)) {
                            return Err(Error::unprocessable(
                                "cidr_excluded",
                                format!("{cidr} overlaps a platform-excluded range"),
                            )
                            .with_references([(
                                format!("rules/{index}/cidr"),
                                format!("{cidr} overlaps a platform-excluded range"),
                            )]));
                        }
                    }
                    _ => {
                        return Err(Error::invalid(
                            "each rule needs exactly one of fqdn or cidr",
                        ));
                    }
                }
            }
            Ok(())
        }
    }
}

fn normalized_ports(mode: EgressMode, mut ports: Vec<u16>) -> Vec<u16> {
    if mode != EgressMode::Public {
        return Vec::new();
    }
    ports.sort_unstable();
    ports.dedup();
    ports
}

/// Compiled content and revision from a row carrying `mode`, `tcp_ports`, `rules`, `revision`.
pub fn definition_row(row: &PgRow) -> Result<(EgressDefinition, i64), Error> {
    let mode: EgressMode = serde_json::from_value(serde_json::Value::String(row.try_get("mode")?))?;
    let tcp_ports = row
        .try_get::<Vec<i32>, _>("tcp_ports")?
        .into_iter()
        .map(|p| u16::try_from(p).map_err(|_| Error::invalid("Invalid stored port")))
        .collect::<Result<_, _>>()?;
    let rules = serde_json::from_value(row.try_get("rules")?)?;
    Ok((
        EgressDefinition {
            mode,
            tcp_ports,
            rules,
        },
        row.try_get("revision")?,
    ))
}

/// Current content of a named policy for compiling a resource's CNP.
pub async fn definition(pool: &PgPool, name: &str) -> Result<(EgressDefinition, i64), Error> {
    let row = sqlx::query("SELECT * FROM resource.egress_policies WHERE name=$1")
        .bind(name)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| Error::conflict("Egress policy no longer exists"))?;
    definition_row(&row)
}

fn policy(row: &PgRow) -> Result<EgressPolicy, Error> {
    let (definition, revision) = definition_row(row)?;
    Ok(EgressPolicy {
        name: row.try_get("name")?,
        revision: u64::try_from(revision).map_err(|_| Error::invalid("Invalid revision"))?,
        mode: definition.mode,
        tcp_ports: definition.tcp_ports,
        rules: definition.rules,
        description: row.try_get("description")?,
        updated_at: crate::timestamp(row.try_get("updated_at")?)?,
        affected_resources: u64::try_from(row.try_get::<i64, _>("affected")?).unwrap_or(0),
    })
}
async fn load(pool: &PgPool, name: &str) -> Result<EgressPolicy, Error> {
    policies(pool, Some(name))
        .await?
        .pop()
        .ok_or_else(Error::not_found)
}
fn admin(a: &Actor) -> Result<(), Error> {
    if a.admin {
        Ok(())
    } else {
        Err(Error::forbidden())
    }
}
fn stored_ports(ports: &[u16]) -> Vec<i32> {
    ports.iter().map(|p| i32::from(*p)).collect()
}

pub async fn list_summaries(
    State(s): State<Arc<ApiState>>,
    Extension(_a): Extension<Actor>,
) -> Result<Json<EgressPolicySummaryList>, Error> {
    let rows =
        sqlx::query("SELECT name,mode,description FROM resource.egress_policies ORDER BY name")
            .fetch_all(&s.store.pool)
            .await?;
    let items = rows
        .iter()
        .map(|row| {
            Ok(EgressPolicySummary {
                name: row.try_get("name")?,
                mode: serde_json::from_value(serde_json::Value::String(row.try_get("mode")?))?,
                description: row.try_get("description")?,
            })
        })
        .collect::<Result<_, Error>>()?;
    Ok(Json(EgressPolicySummaryList { items }))
}
pub async fn admin_list(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
) -> Result<Json<EgressPolicyList>, Error> {
    admin(&a)?;
    let items = policies(&s.store.pool, None).await?;
    Ok(Json(EgressPolicyList { items }))
}
pub async fn admin_get(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(name): Path<String>,
) -> Result<Json<EgressPolicy>, Error> {
    admin(&a)?;
    Ok(Json(load(&s.store.pool, &name).await?))
}
/// Creating an existing name with identical content replays it (200); different content is 409.
pub async fn admin_create(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    MutationJson { typed: body, .. }: MutationJson<CreateEgressPolicy>,
) -> Result<Response, Error> {
    admin(&a)?;
    if !crate::profile::valid_dns_label(&body.name) {
        return Err(Error::invalid("policy name must be a DNS label"));
    }
    let ports = normalized_ports(body.mode, body.tcp_ports);
    validate(body.mode, &ports, &body.rules, &s.worker.facts)?;
    let inserted = sqlx::query("INSERT INTO resource.egress_policies(name,mode,tcp_ports,rules,description) VALUES($1,$2,$3,$4,$5) ON CONFLICT (name) DO NOTHING")
        .bind(&body.name)
        .bind(body.mode.as_str())
        .bind(stored_ports(&ports))
        .bind(serde_json::to_value(&body.rules)?)
        .bind(&body.description)
        .execute(&s.store.pool)
        .await?
        .rows_affected();
    let current = load(&s.store.pool, &body.name).await?;
    if inserted == 1 {
        return Ok((StatusCode::CREATED, Json(current)).into_response());
    }
    if current.mode == body.mode
        && current.tcp_ports == ports
        && current.rules == body.rules
        && current.description == body.description
    {
        return Ok(Json(current).into_response());
    }
    Err(Error::conflict(
        "An egress policy with this name already exists",
    ))
}
pub async fn admin_update(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(name): Path<String>,
    h: HeaderMap,
    MutationJson { typed: body, .. }: MutationJson<UpdateEgressPolicy>,
) -> Result<Json<EgressPolicy>, Error> {
    admin(&a)?;
    let expected = i64::try_from(crate::api::revision(&h)?)
        .map_err(|_| Error::invalid("Invalid If-Match revision"))?;
    let mut tx = s.store.pool.begin().await?;
    let row = sqlx::query("SELECT * FROM resource.egress_policies WHERE name=$1 FOR UPDATE")
        .bind(&name)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(Error::not_found)?;
    let (current, revision) = definition_row(&row)?;
    if revision != expected {
        return Err(Error::conflict("If-Match revision is stale"));
    }
    let mode = body.mode.unwrap_or(current.mode);
    let ports = normalized_ports(mode, body.tcp_ports.unwrap_or(current.tcp_ports));
    let rules = body.rules.unwrap_or(current.rules);
    validate(mode, &ports, &rules, &s.worker.facts)?;
    let description = match body.description {
        Some(description) => description,
        None => row.try_get("description")?,
    };
    sqlx::query("UPDATE resource.egress_policies SET revision=revision+1,mode=$2,tcp_ports=$3,rules=$4,description=$5,updated_at=now() WHERE name=$1")
        .bind(&name)
        .bind(mode.as_str())
        .bind(stored_ports(&ports))
        .bind(serde_json::to_value(&rules)?)
        .bind(description)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(load(&s.store.pool, &name).await?))
}
/// Refused with `policy_in_use` while any live resource was compiled from the policy.
pub async fn admin_delete(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(name): Path<String>,
) -> Result<StatusCode, Error> {
    admin(&a)?;
    delete(&s.store.pool, &name).await?;
    Ok(StatusCode::NO_CONTENT)
}
/// Deletes a policy unless a live resource or the current revision of a Sandbox profile
/// that is not deleted (`sandbox.egress_policy_references`) names it (`policy_in_use`).
pub async fn delete(pool: &PgPool, name: &str) -> Result<(), Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT name FROM resource.egress_policies WHERE name=$1 FOR UPDATE")
        .bind(name)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(Error::not_found)?;
    let users: Vec<Uuid> = sqlx::query_scalar("SELECT resource_id FROM resource.resource_locations WHERE egress_policy=$1 AND lifecycle<>'deleted' ORDER BY resource_id LIMIT 50")
        .bind(name)
        .fetch_all(&mut *tx)
        .await?;
    if !users.is_empty() {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "policy_in_use",
            "Live resources use this egress policy",
        )
        .with_references(
            users
                .into_iter()
                .map(|id| ("resourceId".to_owned(), id.to_string())),
        ));
    }
    let profiles: Vec<String> = sqlx::query_scalar("SELECT profile_name FROM sandbox.egress_policy_references WHERE egress_policy=$1 ORDER BY profile_name LIMIT 50")
        .bind(name)
        .fetch_all(&mut *tx)
        .await?;
    if !profiles.is_empty() {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "policy_in_use",
            "Sandbox profiles use this egress policy",
        )
        .with_references(
            profiles
                .into_iter()
                .map(|profile| ("sandboxProfile".to_owned(), profile)),
        ));
    }
    sqlx::query("DELETE FROM resource.egress_policies WHERE name=$1")
        .bind(name)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::resource::EgressMode::{Allowlist, None as Offline, Public};

    fn facts() -> ClusterNetworkFacts {
        ClusterNetworkFacts {
            pod_cidrs: vec!["10.0.0.0/8".into()],
            service_cidrs: vec!["10.96.0.0/12".into()],
            node_cidrs: vec!["203.0.113.0/24".into()],
            dns_namespace: "kube-system".into(),
            dns_service: "kube-dns".into(),
        }
    }
    fn cidr(value: &str) -> EgressRule {
        EgressRule {
            fqdn: None,
            cidr: Some(value.into()),
            ports: vec![443],
        }
    }
    fn fqdn(value: &str) -> EgressRule {
        EgressRule {
            fqdn: Some(value.into()),
            cidr: None,
            ports: vec![443],
        }
    }
    fn code(result: Result<(), Error>) -> Option<(u16, String)> {
        result.err().map(|e| (e.status.as_u16(), e.code))
    }

    #[test]
    fn allowlist_cidrs_must_be_public_and_canonical() {
        let facts = facts();
        assert!(
            validate(
                Allowlist,
                &[],
                &[cidr("8.8.8.0/24"), fqdn("pypi.org")],
                &facts
            )
            .is_ok()
        );
        for excluded in [
            "0.0.0.0/0",
            "10.1.0.0/16",
            "203.0.113.10/32",
            "172.16.0.0/12",
            "0.0.0.0/4",
        ] {
            assert_eq!(
                code(validate(Allowlist, &[], &[cidr(excluded)], &facts)),
                Some((422, "cidr_excluded".into())),
                "{excluded}"
            );
        }
        let error = validate(
            Allowlist,
            &[],
            &[fqdn("pypi.org"), cidr("10.1.0.0/16")],
            &facts,
        );
        let violation = error
            .err()
            .and_then(|e| e.violations.into_iter().next())
            .map(|v| (v.field, v.code.as_str().to_owned()));
        assert_eq!(
            violation,
            Some(("rules/1/cidr".into(), "cidr_excluded".into()))
        );
        for malformed in ["8.8.8.1/24", "8.8.8.8", "2001:db8::/32", "8.8.8.0/33"] {
            assert_eq!(
                code(validate(Allowlist, &[], &[cidr(malformed)], &facts)).map(|c| c.0),
                Some(400),
                "{malformed}"
            );
        }
    }

    #[test]
    fn rule_shapes_ports_and_mode_consistency() {
        let facts = facts();
        let both = EgressRule {
            fqdn: Some("pypi.org".into()),
            cidr: Some("8.8.8.0/24".into()),
            ports: vec![443],
        };
        let no_ports = EgressRule {
            ports: vec![],
            ..fqdn("pypi.org")
        };
        let zero_port = EgressRule {
            ports: vec![0],
            ..fqdn("pypi.org")
        };
        for rules in [
            vec![both],
            vec![no_ports],
            vec![zero_port],
            vec![fqdn("PyPI.org")],
            vec![fqdn("localhost")],
        ] {
            assert!(
                validate(Allowlist, &[], &rules, &facts).is_err(),
                "{rules:?}"
            );
        }
        assert!(validate(Allowlist, &[], &[], &facts).is_err());
        assert!(
            validate(
                Allowlist,
                &[],
                &vec![fqdn("pypi.org"); MAX_RULES + 1],
                &facts
            )
            .is_err()
        );
        assert!(validate(Allowlist, &[], &[fqdn("*.pythonhosted.org")], &facts).is_ok());
        assert!(validate(Public, &[80, 443], &[], &facts).is_ok());
        assert!(validate(Public, &[], &[], &facts).is_err());
        assert!(validate(Public, &[443], &[fqdn("pypi.org")], &facts).is_err());
        assert!(validate(Offline, &[], &[], &facts).is_ok());
        assert!(validate(Offline, &[443], &[], &facts).is_err());
        assert_eq!(
            normalized_ports(Allowlist, vec![80, 443]),
            Vec::<u16>::new()
        );
        assert_eq!(normalized_ports(Public, vec![443, 80, 443]), vec![80, 443]);
    }
}
