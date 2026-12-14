use super::{ADMIN_GROUP, HsUser, ROUTER_TAG};
use crate::{Error, attached_network};
use contracts::platform::{AccessSnapshot, AccountStatus, ProjectRole, SubjectAccessState};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use uuid::Uuid;

/// Headscale 0.29.7's Username.resolveUser strips a final `@` and resolves
/// provider ID before name or email. Never grant an alias based on a display
/// field, or even a provider ID until Headscale has that exact OIDC identity.
pub(super) struct Identities<'a> {
    pub(super) by_user: HashMap<&'a str, &'a SubjectAccessState>,
    active: HashMap<(&'a str, &'a str), String>,
}

impl<'a> Identities<'a> {
    pub(super) fn bind(snapshot: &'a AccessSnapshot, users: &'a [HsUser]) -> Result<Self, Error> {
        if !snapshot.full {
            return Err(Error::unavailable("Tailnet requires a full access snapshot"));
        }
        let mut subjects = HashMap::with_capacity(snapshot.subjects.len());
        for subject in &snapshot.subjects {
            let issuer = subject.issuer.trim_end_matches('/');
            if !issuer.starts_with("https://") || subject.subject_id.is_empty()
                || subject.subject_id.contains('/')
            {
                continue;
            }
            // Two issuer spellings that would collapse to the same provider ID
            // must not be resolved by whichever row was processed last.
            subjects.entry((issuer, subject.subject_id.as_str()))
                .and_modify(|entry| *entry = None)
                .or_insert(Some(subject));
        }
        let mut by_user = HashMap::new();
        let mut active = HashMap::new();
        for user in users {
            if user.provider != "oidc" || user.id.is_empty() {
                continue;
            }
            let Some(identity) = user.provider_id.rsplit_once('/') else { continue };
            let Some(&Some(subject)) = subjects.get(&identity) else { continue };
            by_user.insert(user.id.as_str(), subject);
            if subject.account_status == Some(AccountStatus::Active) {
                active.insert(
                    (subject.issuer.as_str(), subject.subject_id.as_str()),
                    format!("{}@", user.provider_id),
                );
            }
        }
        Ok(Self { by_user, active })
    }

    fn token<'b>(&'b self, issuer: &'b str, subject: &'b str) -> Option<&'b str> {
        self.active.get(&(issuer, subject)).map(String::as_str)
    }
}

pub(super) fn build<'a>(
    snapshot: &'a AccessSnapshot,
    identities: &'a Identities<'_>,
    subnets: &BTreeMap<Uuid, String>,
    network: &str,
) -> Result<Value, Error> {
    let routing = attached_network::access_route_subnet(network)?;
    let mut groups = BTreeMap::new();
    let mut grants = Vec::new();
    // The group and its grant are inseparable. Referring to an undefined
    // group rejects the entire replacement, leaving old privileges in effect.
    let mut grant = |name: String, members: BTreeSet<&'a str>, destination: &str| {
        if !members.is_empty() {
            grants.push(json!({"src":[name], "dst":[destination], "ip":["*"]}));
            groups.insert(name, members);
        }
    };
    for project in &snapshot.projects {
        let id = project.project_id.as_uuid();
        let Some(cidr) = subnets.get(&id) else { continue };
        if project.deleted || cidr == &routing || !cidr.ends_with("/27")
            || !attached_network::first_usable(cidr).is_ok_and(|ip| attached_network::contains(network, ip))
        {
            continue;
        }
        let members = project.members.iter()
            .filter(|m| matches!(m.role, ProjectRole::Owner | ProjectRole::Editor))
            .filter_map(|m| identities.token(&m.issuer, &m.subject_id))
            .collect();
        grant(format!("group:lw-{}", id.simple()), members, cidr);
    }
    let admins = snapshot.platform_admins.iter()
        .filter_map(|a| identities.token(&a.issuer, &a.subject_id))
        .collect();
    grant(ADMIN_GROUP.to_owned(), admins, network);
    // Empty arrays are intentional: missing both ACLs and grants means allow-all.
    // Only the control-plane-issued, tagged router key may assign this tag.
    Ok(json!({
        "groups": groups, "grants": grants, "acls": [],
        "tagOwners": { (ROUTER_TAG): [] },
        "autoApprovers": { "routes": { (network): [ROUTER_TAG] } }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::{
        ProjectId,
        platform::{AccessMember, AccessSubjectRef, ProjectAccessState},
    };

    const NETWORK: &str = "10.4.0.0/16";
    const ISSUER: &str = "https://auth.example/realms/stage";
    const SUBJECT: &str = "00000000-0000-4000-8000-000000000001";

    fn user(id: &str, issuer: &str) -> HsUser {
        serde_json::from_value(json!({
            "id":id, "name":"shared-name", "email":"shared@example.invalid",
            "provider":"oidc", "providerId":format!("{issuer}/{SUBJECT}")
        })).unwrap()
    }

    fn snapshot() -> AccessSnapshot {
        AccessSnapshot {
            revision: 4,
            full: true,
            organizations: Vec::new(),
            platform_admins: Vec::new(),
            projects: vec![
                ProjectAccessState {
                    project_id: ProjectId::new(), organization_id: None,
                    deleted: false, members: Vec::new(), dns_label: None,
                },
                ProjectAccessState {
                    project_id: ProjectId::new(), organization_id: None,
                    deleted: false, members: Vec::new(), dns_label: None,
                },
            ],
            subjects: vec![SubjectAccessState {
                issuer: ISSUER.into(), subject_id: SUBJECT.into(),
                account_status: Some(AccountStatus::Active),
                ssh_keys: Vec::new(), username: Some("shared-name".into()), email: None,
            }],
        }
    }

    fn member() -> AccessMember {
        AccessMember {
            issuer: ISSUER.into(), subject_id: SUBJECT.into(), role: ProjectRole::Editor,
        }
    }

    fn render(snapshot: &AccessSnapshot, users: &[HsUser]) -> Value {
        let subnets = BTreeMap::from([
            (snapshot.projects[0].project_id.as_uuid(), "10.4.0.32/27".into()),
            (snapshot.projects[1].project_id.as_uuid(), "10.4.0.64/27".into()),
        ]);
        let identities = Identities::bind(snapshot, users).unwrap();
        build(snapshot, &identities, &subnets, NETWORK).unwrap()
    }

    fn assert_closed(policy: &Value) {
        assert_eq!(policy["groups"], json!({}));
        assert_eq!(policy["grants"], json!([]));
        assert_eq!(policy["acls"], json!([]));
        assert_eq!(policy["autoApprovers"]["routes"], json!({(NETWORK):[ROUTER_TAG]}));
        assert_eq!(policy["tagOwners"][ROUTER_TAG], json!([]));
    }

    #[test]
    fn empty_consumer_subnets_never_reference_undefined_groups_and_revocation_replaces_grants() {
        let mut state = snapshot();
        let users = [user("3", ISSUER)];
        assert_closed(&render(&state, &users));
        state.projects[1].members.push(member());
        let policy = render(&state, &users);
        let group = format!("group:lw-{}", state.projects[1].project_id.as_uuid().simple());
        assert_eq!(policy["groups"], json!({(group.as_str()):[format!("{ISSUER}/{SUBJECT}@")]}));
        assert_eq!(policy["grants"], json!([{"src":[group],"dst":["10.4.0.64/27"],"ip":["*"]}]));
        state.projects[1].members.clear();
        assert_closed(&render(&state, &users));
    }

    #[test]
    fn even_an_admin_requires_a_live_exact_oidc_binding_not_email_or_display_name() {
        let mut state = snapshot();
        state.platform_admins.push(AccessSubjectRef { issuer: ISSUER.into(), subject_id: SUBJECT.into() });
        let mut unrelated = user("4", "https://other.example/realms/stage");
        assert_closed(&render(&state, std::slice::from_ref(&unrelated)));
        unrelated.provider = "cli".into();
        unrelated.provider_id.clear();
        assert_closed(&render(&state, std::slice::from_ref(&unrelated)));
        let users = [unrelated, user("3", ISSUER)];
        let identities = Identities::bind(&state, &users).unwrap();
        assert!(!identities.by_user.contains_key("4"));
        assert_eq!(identities.by_user["3"].issuer, ISSUER);
        let policy = render(&state, &users);
        assert_eq!(policy["groups"][ADMIN_GROUP], json!([format!("{ISSUER}/{SUBJECT}@")]));
        assert_eq!(policy["grants"], json!([{"src":[ADMIN_GROUP],"dst":[NETWORK],"ip":["*"]}]));
        state.subjects[0].account_status = Some(AccountStatus::Disabled);
        assert_closed(&render(&state, &users));
        state.subjects[0].account_status = Some(AccountStatus::Active);
        state.platform_admins.clear();
        assert_closed(&render(&state, &users));
    }

    #[test]
    fn viewer_disabled_unbound_and_deleted_memberships_are_not_network_access() {
        let mut state = snapshot();
        state.projects[0].members.push(member());
        let users = [user("3", ISSUER)];
        assert_closed(&render(&state, &[]));
        for status in [None, Some(AccountStatus::Disabled), Some(AccountStatus::Provisioning)] {
            state.subjects[0].account_status = status;
            assert_closed(&render(&state, &users));
        }
        state.subjects[0].account_status = Some(AccountStatus::Active);
        state.projects[0].members[0].role = ProjectRole::Viewer;
        assert_closed(&render(&state, &users));
        state.projects[0].members[0].role = ProjectRole::Owner;
        state.projects[0].deleted = true;
        assert_closed(&render(&state, &users));
        state.projects[0].deleted = false;
        let identities = Identities::bind(&state, &users).unwrap();
        for cidr in ["10.4.0.0/27", "10.4.0.0/16", "10.5.0.32/27"] {
            let subnets = BTreeMap::from([(state.projects[0].project_id.as_uuid(), cidr.into())]);
            assert_closed(&build(&state, &identities, &subnets, NETWORK).unwrap());
        }
        state.full = false;
        assert!(Identities::bind(&state, &users).is_err());
    }
}
