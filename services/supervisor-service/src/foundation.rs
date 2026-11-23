//! M8 mutations (accounts, organizations, policies, announcements and personal
//! data). They share the receipt transaction, attribution and replay of
//! `Store::change`; each concrete mutation lives with its domain module.
use crate::{Error, identity::Actor, mutations::ChangeResult, store};
use contracts::{
    OperationId,
    platform::{
        AddOrganizationSubject, AddSshKey, CreateAccount, CreateAnnouncement, CreateAssignmentRule,
        CreateFeedback, CreateOrganization, PublishPolicy, ResolveFeedback, UpdateAccount,
        UpdateOrganization, UpdateSiteSettings,
    },
};
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccountAction {
    ResetPassword,
    Disable,
    Enable,
}

pub enum FoundationChange {
    CreateAccount(CreateAccount),
    ImportAccounts(String),
    Account {
        id: Uuid,
        action: AccountAction,
    },
    UpdateAccount {
        id: Uuid,
        revision: u64,
        body: UpdateAccount,
    },
    DisableAccounts(String),
    CreateOrganization(CreateOrganization),
    UpdateOrganization {
        id: Uuid,
        revision: u64,
        body: UpdateOrganization,
    },
    DeleteOrganization {
        id: Uuid,
        revision: u64,
    },
    AddOrganizationSubject {
        id: Uuid,
        admin: bool,
        body: AddOrganizationSubject,
    },
    RemoveOrganizationSubject {
        id: Uuid,
        admin: bool,
        subject: String,
        issuer: String,
    },
    CreateRule {
        id: Uuid,
        body: CreateAssignmentRule,
    },
    DeleteRule {
        id: Uuid,
        rule: Uuid,
    },
    ImportOrganizationMembers {
        id: Uuid,
        csv: String,
    },
    PublishPolicy(PublishPolicy),
    CreateAnnouncement(CreateAnnouncement),
    WithdrawAnnouncement {
        id: Uuid,
    },
    AddSshKey(AddSshKey),
    DeleteSshKey {
        id: Uuid,
    },
    UpdateSiteSettings(UpdateSiteSettings),
    CreateFeedback(CreateFeedback),
    ResolveFeedback {
        id: Uuid,
        body: ResolveFeedback,
    },
}

impl FoundationChange {
    #[allow(clippy::too_many_lines, reason = "one flat route table per change")]
    pub(crate) fn identity(&self) -> (&'static str, &'static str, &'static str, Value) {
        const ORG: &str = "/api/v1/admin/organizations/{id}";
        match self {
            Self::CreateAccount(_) => {
                ("createAccount", "POST", "/api/v1/admin/accounts", json!({}))
            }
            Self::ImportAccounts(_) => (
                "importAccounts",
                "POST",
                "/api/v1/admin/accounts/import",
                json!({}),
            ),
            Self::Account { id, action } => {
                let (operation, route) = match action {
                    AccountAction::ResetPassword => (
                        "resetAccountPassword",
                        "/api/v1/admin/accounts/{id}/reset-password",
                    ),
                    AccountAction::Disable => {
                        ("disableAccount", "/api/v1/admin/accounts/{id}/disable")
                    }
                    AccountAction::Enable => {
                        ("enableAccount", "/api/v1/admin/accounts/{id}/enable")
                    }
                };
                (operation, "POST", route, json!({"id":id}))
            }
            Self::UpdateAccount { id, .. } => (
                "updateAccount",
                "PATCH",
                "/api/v1/admin/accounts/{id}",
                json!({"id":id}),
            ),
            Self::DisableAccounts(_) => (
                "disableAccounts",
                "POST",
                "/api/v1/admin/accounts/disable",
                json!({}),
            ),
            Self::CreateOrganization(_) => (
                "createOrganization",
                "POST",
                "/api/v1/admin/organizations",
                json!({}),
            ),
            Self::UpdateOrganization { id, .. } => {
                ("updateOrganization", "PATCH", ORG, json!({"id":id}))
            }
            Self::DeleteOrganization { id, .. } => {
                ("deleteOrganization", "DELETE", ORG, json!({"id":id}))
            }
            Self::AddOrganizationSubject { id, admin, .. } => (
                if *admin {
                    "addOrganizationAdmin"
                } else {
                    "addOrganizationMember"
                },
                "POST",
                if *admin {
                    "/api/v1/admin/organizations/{id}/admins"
                } else {
                    "/api/v1/admin/organizations/{id}/members"
                },
                json!({"id":id}),
            ),
            Self::RemoveOrganizationSubject {
                id,
                admin,
                subject,
                issuer,
            } => (
                if *admin {
                    "deleteOrganizationAdmin"
                } else {
                    "deleteOrganizationMember"
                },
                "DELETE",
                if *admin {
                    "/api/v1/admin/organizations/{id}/admins/{subjectId}"
                } else {
                    "/api/v1/admin/organizations/{id}/members/{subjectId}"
                },
                json!({"id":id,"subjectId":subject,"issuer":issuer}),
            ),
            Self::CreateRule { id, .. } => (
                "createAssignmentRule",
                "POST",
                "/api/v1/admin/organizations/{id}/rules",
                json!({"id":id}),
            ),
            Self::DeleteRule { id, rule } => (
                "deleteAssignmentRule",
                "DELETE",
                "/api/v1/admin/organizations/{id}/rules/{ruleId}",
                json!({"id":id,"ruleId":rule}),
            ),
            Self::ImportOrganizationMembers { id, .. } => (
                "importOrganizationMembers",
                "POST",
                "/api/v1/admin/organizations/{id}/import",
                json!({"id":id}),
            ),
            Self::PublishPolicy(_) => {
                ("publishPolicy", "POST", "/api/v1/admin/policies", json!({}))
            }
            Self::CreateAnnouncement(_) => (
                "createAnnouncement",
                "POST",
                "/api/v1/admin/announcements",
                json!({}),
            ),
            Self::WithdrawAnnouncement { id } => (
                "withdrawAnnouncement",
                "DELETE",
                "/api/v1/admin/announcements/{id}",
                json!({"id":id}),
            ),
            Self::AddSshKey(_) => ("addSshKey", "POST", "/api/v1/me/ssh-keys", json!({})),
            Self::DeleteSshKey { id } => (
                "deleteSshKey",
                "DELETE",
                "/api/v1/me/ssh-keys/{id}",
                json!({"id":id}),
            ),
            Self::UpdateSiteSettings(_) => (
                "updateSiteSettings",
                "PUT",
                "/api/v1/admin/site-settings",
                json!({}),
            ),
            Self::CreateFeedback(_) => ("createFeedback", "POST", "/api/v1/feedback", json!({})),
            Self::ResolveFeedback { id, .. } => (
                "resolveFeedback",
                "POST",
                "/api/v1/admin/feedback/{id}/resolve",
                json!({"id":id}),
            ),
        }
    }
    fn personal(&self) -> bool {
        matches!(
            self,
            Self::AddSshKey(_) | Self::DeleteSshKey { .. } | Self::CreateFeedback(_)
        )
    }
}

/// Replays are scoped to the original caller by the receipt; administration
/// replays additionally require the caller to still be a platform administrator.
pub(crate) fn authorize_replay(actor: &Actor, change: &FoundationChange) -> Result<(), Error> {
    if change.personal() {
        actor.require_person()
    } else {
        store::require_admin(actor)
    }
}

pub(crate) async fn apply(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    change: FoundationChange,
    operation: OperationId,
    smtp: bool,
) -> Result<ChangeResult, Error> {
    use crate::{accounts, notify, organizations as orgs, profile};
    authorize_replay(actor, &change)?;
    match change {
        FoundationChange::CreateAccount(body) => accounts::create(tx, actor, body, operation).await,
        FoundationChange::ImportAccounts(csv) => accounts::import(tx, actor, &csv, operation).await,
        FoundationChange::Account { id, action } => {
            accounts::act(tx, actor, id, action, operation).await
        }
        FoundationChange::DisableAccounts(csv) => {
            accounts::disable_batch(tx, actor, &csv, operation).await
        }
        FoundationChange::UpdateAccount { id, revision, body } => {
            accounts::update(tx, id, revision, &body, operation).await
        }
        FoundationChange::CreateOrganization(body) => orgs::create(tx, body).await,
        FoundationChange::UpdateOrganization { id, revision, body } => {
            orgs::update(tx, id, revision, body).await
        }
        FoundationChange::DeleteOrganization { id, revision } => {
            orgs::delete(tx, id, revision).await
        }
        FoundationChange::AddOrganizationSubject { id, admin, body } => {
            orgs::add_subject(tx, id, admin, body).await
        }
        FoundationChange::RemoveOrganizationSubject {
            id,
            admin,
            subject,
            issuer,
        } => orgs::remove_subject(tx, id, admin, &issuer, &subject).await,
        FoundationChange::CreateRule { id, body } => orgs::create_rule(tx, id, body).await,
        FoundationChange::DeleteRule { id, rule } => orgs::delete_rule(tx, id, rule).await,
        FoundationChange::ImportOrganizationMembers { id, csv } => {
            orgs::import(tx, actor, id, &csv, operation).await
        }
        FoundationChange::PublishPolicy(body) => {
            crate::policies::publish(tx, actor, body, operation).await
        }
        FoundationChange::CreateAnnouncement(body) => {
            notify::create_announcement(tx, actor, body).await
        }
        FoundationChange::WithdrawAnnouncement { id } => {
            notify::withdraw_announcement(tx, id).await
        }
        FoundationChange::AddSshKey(body) => profile::add_ssh_key(tx, actor, body).await,
        FoundationChange::DeleteSshKey { id } => profile::delete_ssh_key(tx, actor, id).await,
        FoundationChange::UpdateSiteSettings(body) => {
            profile::update_site(tx, body, operation).await
        }
        FoundationChange::CreateFeedback(body) => profile::create_feedback(tx, actor, body).await,
        FoundationChange::ResolveFeedback { id, body } => {
            profile::resolve_feedback(tx, actor, id, body, smtp).await
        }
    }
}

/// A synchronous result that is not attached to a project.
pub(crate) fn object_result(object_id: Uuid, body: Value, status: u16) -> ChangeResult {
    ChangeResult {
        status,
        project_id: None,
        object_id,
        body,
        background: false,
    }
}
