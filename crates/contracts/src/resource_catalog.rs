use crate::platform_catalog::{PlatformRoute, register};
use crate::resource::{
    Artifact, BuiltinImageRef, CancelExecution, Cluster, ContainerResourceSpec, CreateEgressPolicy,
    CreateExecution, CreateImage, CreateResource, CreateTerminal, CreatedImage, EgressPolicy,
    EgressPolicyList, EgressPolicySummaryList, Execution, ExecutionEvent, FileList, FileText,
    FileWrite, Image, ImageList, LxcCatalog, Page, PublishArtifacts, PublishedArtifacts, Resource,
    ResourceManifest, ResourceMetrics, ResourceOperation, Terminal, TerminalHandoff,
    UpdateEgressPolicy, UpdateImage, UpdateResource,
};
use serde_json::{Value, json};
pub const ARTIFACT_BACKUP_LIST: &str = "/internal/v1/artifact-backup/artifacts";
pub const ARTIFACT_BACKUP_ITEM: &str =
    "/internal/v1/artifact-backup/projects/{projectId}/artifacts/{artifactId}";

macro_rules! route {
    ($id:literal,$method:literal,$path:expr,$body:expr,$response:literal,$status:literal,$revision:literal,$list:literal,$internal:literal) => {
        PlatformRoute {
            id: $id,
            method: $method,
            path: $path,
            body: $body,
            response: $response,
            status: $status,
            if_match: $revision,
            list: $list,
            internal: $internal,
        }
    };
}
#[rustfmt::skip]
pub const RESOURCE_ROUTES: &[PlatformRoute] = &[
    route!("getCluster", "get", "/api/v1/clusters/{id}", None, "Cluster", 200, false, false, false),
    route!("listClusters", "get", "/api/v1/clusters", None, "ClusterPage", 200, false, true, false),
    route!("registerCluster", "post", "/api/v1/clusters", Some("RegisterCluster"), "Cluster", 200, false, false, false),
    route!("updateCluster", "patch", "/api/v1/clusters/{id}", Some("UpdateCluster"), "Cluster", 200, true, false, false),
    route!("getClusterCapabilities", "get", "/api/v1/clusters/{id}/capabilities", None, "ClusterCapabilities", 200, false, false, false),
    route!("retryResourceOperation", "post", "/api/v1/resources/operations/{id}/retry", None, "AcceptedOperation", 202, false, false, false),
    route!("createResource", "post", "/api/v1/resources", Some("CreateResource"),
        "AcceptedOperation",
        202,
        false,
        false,
        false
    ),
    route!("listResources", "get", "/api/v1/resources", None, "ResourcePage", 200, false, true, false),
    route!("getResource", "get", "/api/v1/resources/{id}", None, "Resource", 200, false, false, false),
    route!("updateResource", "patch", "/api/v1/resources/{id}", Some("UpdateResource"),
        "AcceptedOperation",
        202,
        true,
        false,
        false
    ),
    route!("deleteResource", "delete", "/api/v1/resources/{id}", None, "AcceptedOperation", 202, false, false, false),
    route!("startResource", "post", "/api/v1/resources/{id}/start", None, "AcceptedOperation", 202, false, false, false),
    route!("stopResource", "post", "/api/v1/resources/{id}/stop", None, "AcceptedOperation", 202, false, false, false),
    route!("exportResource", "post", "/api/v1/resources/{id}/export", None, "AcceptedOperation", 202, false, false, false),
    route!("getResourceManifest", "get", "/api/v1/resources/{id}/manifest", None, "ResourceManifest", 200, false, false, false),
    route!("putResourceManifest", "put", "/api/v1/resources/{id}/manifest", Some("ResourceManifest"),
        "AcceptedOperation",
        202,
        true,
        false,
        false
    ),
    route!("getResourceOperation", "get", "/api/v1/resources/operations/{id}", None, "ResourceOperation", 200, false, false, false),
    route!("cancelResourceOperation", "post", "/api/v1/resources/operations/{id}/cancel", None, "ResourceOperation", 200, false, false, false),
    route!("createResourceExecution", "post", "/api/v1/resources/{id}/executions", Some("CreateExecution"),
        "Execution",
        202,
        false,
        false,
        false
    ),
    route!("listResourceExecutions", "get", "/api/v1/resources/{id}/executions", None, "ExecutionPage", 200, false, true, false),
    route!("getResourceExecution", "get", "/api/v1/resources/{id}/executions/{executionId}", None, "Execution", 200, false, false, false),
    route!("streamResourceExecutionEvents", "get", "/api/v1/resources/{id}/executions/{executionId}/events", None, "ExecutionEvent", 200, false, false, false),
    route!("cancelResourceExecution", "post", "/api/v1/resources/{id}/executions/{executionId}/cancel", Some("CancelExecution"),
        "Execution",
        200,
        false,
        false,
        false
    ),
    route!("getResourceFiles", "get", "/api/v1/resources/{id}/files", None, "FileList", 200, false, false, false),
    route!("putResourceFile", "put", "/api/v1/resources/{id}/files", None, "FileWrite", 200, false, false, false),
    route!("publishResourceArtifacts", "post", "/api/v1/resources/{id}/artifacts", Some("PublishArtifacts"),
        "PublishedArtifacts",
        201,
        false,
        false,
        false
    ),
    route!("listResourceArtifacts", "get", "/api/v1/resources/{id}/artifacts", None, "ArtifactPage", 200, false, true, false),
    route!("getArtifact", "get", "/api/v1/artifacts/{artifactId}", None, "Artifact", 200, false, false, false),
    route!("deleteArtifact", "delete", "/api/v1/artifacts/{artifactId}", None, "Artifact", 204, false, false, false),
    route!("downloadArtifact", "get", "/api/v1/artifacts/{artifactId}/download", None, "Artifact", 302, false, false, false),
    route!("createResourceTerminal", "post", "/api/v1/resources/{id}/terminals", Some("CreateTerminal"),
        "Terminal",
        201,
        false,
        false,
        false
    ),
    route!("getResourceTerminal", "get", "/api/v1/terminals/{terminalId}", None, "Terminal", 200, false, false, false),
    route!("getResourceMetrics", "get", "/api/v1/resources/{id}/metrics", None, "ResourceMetrics", 200, false, false, false),
    route!("attachResourceTerminal", "get", "/internal/v1/terminals/{terminalId}/stream", None, "Terminal", 101, false, false, true),
    route!("authorizeResourceTerminal", "post", "/internal/v1/terminals/{terminalId}/authorize", None, "AuthorizedEndpoint", 200, false, false, true),
    route!("connectTerminal", "post", "/api/v1/terminals/{terminalId}/connect", None, "TerminalHandoff", 200, false, false, false),
    route!("createResourceConsole", "post", "/api/v1/resources/{id}/consoles", Some("CreateConsole"),
        "Console",
        201,
        false,
        false,
        false
    ),
    route!("authorizeResourceConsole", "post", "/internal/v1/consoles/{consoleId}/authorize", None, "AuthorizedEndpoint", 200, false, false, true),
    route!("attachResourceConsole", "get", "/internal/v1/consoles/{consoleId}/stream", None, "Console", 101, false, false, true),
    route!("connectConsole", "post", "/api/v1/consoles/{consoleId}/connect", None, "TerminalHandoff", 200, false, false, false),
    route!("createResourceTunnel", "post", "/api/v1/resources/{id}/tunnels", Some("CreateTunnel"),
        "Tunnel",
        201,
        false,
        false,
        false
    ),
    route!("authorizeResourceTunnel", "post", "/internal/v1/tunnels/{tunnelId}/authorize", None, "AuthorizedEndpoint", 200, false, false, true),
    route!("attachResourceTunnel", "get", "/internal/v1/tunnels/{tunnelId}/stream", None, "Tunnel", 101, false, false, true),
    route!("listEgressPolicySummaries", "get", "/api/v1/egress-policies", None, "EgressPolicySummaryList", 200, false, false, false),
    route!("listEgressPolicies", "get", "/api/v1/admin/egress-policies", None, "EgressPolicyList", 200, false, false, false),
    route!("createEgressPolicy", "post", "/api/v1/admin/egress-policies", Some("CreateEgressPolicy"),
        "EgressPolicy",
        201,
        false,
        false,
        false
    ),
    route!("getEgressPolicy", "get", "/api/v1/admin/egress-policies/{name}", None, "EgressPolicy", 200, false, false, false),
    route!("updateEgressPolicy", "patch", "/api/v1/admin/egress-policies/{name}", Some("UpdateEgressPolicy"),
        "EgressPolicy",
        200,
        true,
        false,
        false
    ),
    route!("deleteEgressPolicy", "delete", "/api/v1/admin/egress-policies/{name}", None, "EgressPolicy", 204, false, false, false),
    route!("listImages", "get", "/api/v1/images", None, "ImageList", 200, false, false, false),
    route!("createProjectImage", "post", "/api/v1/images", Some("CreateImage"),
        "ImageUpload",
        201,
        false,
        false,
        false
    ),
    route!("getProjectImage", "get", "/api/v1/images/{id}", None, "Image", 200, false, false, false),
    route!("completeProjectImageUpload", "post", "/api/v1/images/{id}/complete", None, "Image", 200, false, false, false),
    route!("deleteProjectImage", "delete", "/api/v1/images/{id}", None, "Image", 204, false, false, false),
    route!("listAdminImages", "get", "/api/v1/admin/images", None, "ImageList", 200, false, false, false),
    route!("createImage", "post", "/api/v1/admin/images", Some("CreateImage"),
        "CreatedImage",
        201,
        false,
        false,
        false
    ),
    route!("getLxcCatalog", "get", "/api/v1/admin/images/lxc-catalog", None, "LxcCatalog", 200, false, false, false),
    route!("getImage", "get", "/api/v1/admin/images/{id}", None, "Image", 200, false, false, false),
    route!("updateImage", "patch", "/api/v1/admin/images/{id}", Some("UpdateImage"),
        "Image",
        200,
        true,
        false,
        false
    ),
    route!("deleteImage", "delete", "/api/v1/admin/images/{id}", None, "Image", 204, false, false, false),
    route!("completeImageUpload", "post", "/api/v1/admin/images/{id}/complete", None, "Image", 200, false, false, false),
    route!("promoteImage", "post", "/api/v1/admin/images/{id}/promote", Some("PromoteImage"),
        "Image",
        200,
        false,
        false,
        false
    ),
    route!("getBuiltinImage", "get", "/internal/v1/images/builtin/{builtinName}", None, "BuiltinImageRef", 200, false, false, true),
    route!("listAdminNodes", "get", "/api/v1/admin/nodes", None, "AdminNodeList", 200, false, false, false),
    route!("updateAdminNode", "patch", "/api/v1/admin/nodes/{nodeName}", Some("UpdateNode"),
        "AdminNode",
        200,
        true,
        false,
        false
    ),
    route!("listNodeGroups", "get", "/api/v1/node-groups", None, "NodeGroupList", 200, false, false, false),
    route!("getAdminProjectLimits", "get", "/api/v1/admin/project-limits/{projectId}", None, "ProjectLimits", 200, false, false, false),
    route!("getAdminCourseLimits", "get", "/api/v1/admin/course-limits/{courseId}", None, "CourseLimits", 200, false, false, false),
    route!("putAdminProjectLimits", "put", "/api/v1/admin/project-limits/{projectId}", Some("PutProjectLimits"),
        "ProjectLimits",
        200,
        true,
        false,
        false
    ),
    route!("getProjectLimits", "get", "/api/v1/project-limits/{projectId}", None, "ProjectLimits", 200, false, false, false),
    route!("validateContainerProfile", "post", "/internal/v1/container-profiles/validate", Some("ContainerProfile"),
        "ContainerProfile",
        204,
        false,
        false,
        true
    ),
    route!("validateGrader", "post", crate::experiment::VALIDATE_GRADER, Some("GraderCheck"), "GraderCheck", 204, false, false, true),
    route!("getResourceLogs", "get", "/api/v1/resources/{id}/logs", None, "Resource", 200, false, false, false),
    route!("listAdminQueues", "get", "/api/v1/admin/queues", None, "QueueOverview", 200, false, false, false),
    route!("putAdminQueueQuota", "put", "/api/v1/admin/queues/{nodeGroup}", Some("PutQueueQuota"),
        "QueueQuota",
        200,
        true,
        false,
        false
    ),
    route!("offboardSubject", "post", "/internal/v1/subjects/offboard", Some("OffboardSubject"),
        "OffboardReceipt",
        200,
        false,
        false,
        true
    ),
    route!("purgeProject", "post", "/internal/v1/projects/{id}/purge", None, "ProjectPurge", 202, false, false, true),
    route!("getProjectPurge", "get", "/internal/v1/projects/{id}/purge", None, "ProjectPurge", 200, false, false, true),
    // M12 node administration preview: Supervisor reads the running workloads
    // and GPU holders of one node without holding cluster RBAC itself.
    route!("getNodeDiagnosticsInternal", "get", "/internal/v1/nodes/{nodeName}/diagnostics", None, "NodeDiagnostics", 200, false, false, true),
    route!("getNodeImpactInternal", "get", "/internal/v1/nodes/{nodeName}/impact", None, "NodeImpact", 200, false, false, true),
    route!("applyNodeStep", "post", "/internal/v1/nodes/{nodeName}/operations", Some("OpNodeResult"), "OpNodeResult", 200, false, false, true),
    // M9 resource governance.
    route!("listPools", "get", "/api/v1/pools", None, "PoolPage", 200, false, true, false),
    route!("getPool", "get", "/api/v1/pools/{id}", None, "Pool", 200, false, false, false),
    route!("getPoolAllocation", "get", "/api/v1/pools/{id}/allocation", None, "PoolAllocation", 200, false, false, false),
    route!("updatePool", "patch", "/api/v1/pools/{id}", Some("UpdatePool"), "Pool", 200, true, false, false),
    route!("createResourceRequest", "post", "/api/v1/resource-requests", Some("CreateResourceRequest"),
        "ResourceRequest",
        202,
        false,
        false,
        false
    ),
    route!("listResourceRequests", "get", "/api/v1/resource-requests", None, "ResourceRequestPage", 200, false, true, false),
    route!("approveResourceRequest", "post", "/api/v1/resource-requests/{id}/approve", Some("DecideResourceRequest"),
        "ResourceRequest",
        200,
        false,
        false,
        false
    ),
    route!("rejectResourceRequest", "post", "/api/v1/resource-requests/{id}/reject", Some("DecideResourceRequest"),
        "ResourceRequest",
        200,
        false,
        false,
        false
    ),
    route!("cancelResourceRequest", "post", "/api/v1/resource-requests/{id}/cancel", None, "ResourceRequest", 200, false, false, false),
    route!("listReservations", "get", "/api/v1/reservations", None, "ReservationPage", 200, false, true, false),
    route!("createReservation", "post", "/api/v1/reservations", Some("CreateReservation"), "Reservation", 201, false, false, false),
    route!("approveReservation", "post", "/api/v1/reservations/{reservationId}/approve", None, "Reservation", 200, true, false, false),
    route!("cancelReservation", "post", "/api/v1/reservations/{reservationId}/cancel", None, "Reservation", 200, true, false, false),
    route!("getAdminUsage", "get", "/api/v1/admin/usage", None, "UsageExportPage", 200, false, true, false),
    route!("listCreditOperations", "get", "/api/v1/admin/credits/operations", None, "CreditOperationPage", 200, false, true, false),
    route!("createCreditOperation", "post", "/api/v1/admin/credits/operations", Some("CreditOperationRequest"),
        "CreditOperation",
        200,
        false,
        false,
        false
    ),
    route!("batchCredits", "post", "/api/v1/admin/credits/batch", Some("CreditsBatchRequest"),
        "CreditsBatchResult",
        200,
        false,
        false,
        false
    ),
    route!("listRates", "get", "/api/v1/admin/rates", None, "RateVersionPage", 200, false, true, false),
    route!("publishRate", "post", "/api/v1/admin/rates", Some("PublishRateVersion"), "RateVersion", 201, false, false, false),
    route!("getBillingSettings", "get", "/api/v1/admin/billing-settings", None, "BillingSettings", 200, false, false, false),
    route!("putBillingSettings", "put", "/api/v1/admin/billing-settings", Some("UpdateBillingSettings"),
        "BillingSettings",
        200,
        false,
        false,
        false
    ),
    route!("getProjectCreditAccount", "get", "/api/v1/billing/projects/{projectId}/account", None, "CreditAccount", 200, false, false, false),
    route!("listProjectCreditEntries", "get", "/api/v1/billing/projects/{projectId}/entries", None, "CreditEntryPage", 200, false, true, false),
    route!("listProjectUsage", "get", "/api/v1/billing/projects/{projectId}/usage", None, "UsageIntervalPage", 200, false, true, false),
    route!("listProjectCharges", "get", "/api/v1/billing/projects/{projectId}/charges", None, "ChargePage", 200, false, true, false),
    route!("getProjectBalanceAlert", "get", "/api/v1/billing/projects/{projectId}/alert-threshold", None, "BalanceAlert", 200, false, false, false),
    route!("putProjectBalanceAlert", "put", "/api/v1/billing/projects/{projectId}/alert-threshold", Some("UpdateBalanceAlertThreshold"),
        "BalanceAlert",
        200,
        false,
        false,
        false
    ),
    route!("listBackupArtifacts", "get", ARTIFACT_BACKUP_LIST, None, "BackupArtifactPage", 200, false, true, true),
    route!("getBackupArtifact", "get", ARTIFACT_BACKUP_ITEM, None, "BackupArtifact", 200, false, false, true),
    // Internal pool creation for Supervisor (organization pools) and Experiment (course pools).
    route!("createPool", "post", "/internal/v1/pools", Some("CreatePool"), "Pool", 201, false, false, true),
    route!("deletePool", "delete", "/internal/v1/pools/{id}", None, "Pool", 200, false, false, true),
    route!("getInternalPoolAllocation", "get", "/internal/v1/pools/{id}/allocation", None, "PoolAllocation", 200, false, false, true),
    route!("listMyDevices", "get", "/api/v1/me/devices", None, "TailnetDeviceList", 200, false, false, false),
    route!("deleteMyDevice", "delete", "/api/v1/me/devices/{deviceId}", None, "TailnetDevice", 204, false, false, false),
    route!("listAdminDevices", "get", "/api/v1/admin/devices", None, "TailnetDeviceList", 200, false, false, false),
    route!("listAdminDeviceFlows", "get", "/api/v1/admin/devices/flows", None, "TailnetFlowPage", 200, false, true, false),
];
pub fn apply(document: &mut Value, internal: bool) -> Result<(), serde_json::Error> {
    macro_rules! schema {
        ($name:literal,$ty:ty) => {
            register::<$ty>(document, $name)?
        };
    }
    schema!("Cluster", Cluster);
    schema!("ClusterPage", Page<Cluster>);
    schema!("RegisterCluster", crate::resource::RegisterCluster);
    schema!("UpdateCluster", crate::resource::UpdateCluster);
    schema!("ClusterCapabilities", crate::resource::ClusterCapabilities);
    schema!("CreateResource", CreateResource);
    schema!("Resource", Resource);
    schema!("ResourcePage", Page<Resource>);
    schema!("UpdateResource", UpdateResource);
    schema!("ResourceManifest", ResourceManifest);
    schema!("ResourceOperation", ResourceOperation);
    schema!("CreateExecution", CreateExecution);
    schema!("Execution", Execution);
    schema!("ExecutionPage", Page<Execution>);
    schema!("ExecutionEvent", ExecutionEvent);
    schema!("CancelExecution", CancelExecution);
    schema!("FileList", FileList);
    schema!("FileText", FileText);
    schema!("FileWrite", FileWrite);
    schema!("PublishArtifacts", PublishArtifacts);
    schema!("PublishedArtifacts", PublishedArtifacts);
    schema!("Artifact", Artifact);
    schema!("ArtifactPage", Page<Artifact>);
    if internal {
        schema!("GraderCheck", crate::experiment::GraderCheck);
        schema!("BackupArtifact", crate::resource::BackupArtifact);
        schema!("BackupArtifactPage", Page<crate::resource::BackupArtifact>);
    }
    schema!("CreateTerminal", CreateTerminal);
    schema!("Terminal", Terminal);
    schema!("TerminalHandoff", TerminalHandoff);
    schema!("CreateConsole", crate::resource::CreateConsole);
    schema!("Console", crate::resource::Console);
    schema!("CreateTunnel", crate::resource::CreateTunnel);
    schema!("Tunnel", crate::resource::Tunnel);
    schema!("ResourceMetrics", ResourceMetrics);
    schema!("ContainerResourceSpec", ContainerResourceSpec);
    schema!("VmResourceSpec", crate::resource::VmResourceSpec);
    schema!("TaskResourceSpec", crate::resource::TaskResourceSpec);
    schema!("NetworkResourceSpec", crate::resource::NetworkResourceSpec);
    schema!("EgressPolicy", EgressPolicy);
    schema!("EgressPolicyList", EgressPolicyList);
    schema!("EgressPolicySummaryList", EgressPolicySummaryList);
    schema!("CreateEgressPolicy", CreateEgressPolicy);
    schema!("UpdateEgressPolicy", UpdateEgressPolicy);
    schema!("Image", Image);
    schema!("ImageList", ImageList);
    schema!("CreateImage", CreateImage);
    schema!("CreatedImage", CreatedImage);
    schema!("UpdateImage", UpdateImage);
    schema!("ImageScan", crate::resource::ImageScan);
    schema!("ImageUpload", crate::resource::ImageUpload);
    schema!("PromoteImage", crate::resource::PromoteImage);
    schema!("LxcCatalog", LxcCatalog);
    schema!("BuiltinImageRef", BuiltinImageRef);
    schema!("AdminNode", crate::resource::AdminNode);
    schema!("AdminNodeList", crate::resource::AdminNodeList);
    schema!("UpdateNode", crate::resource::UpdateNode);
    schema!("NodeGroupList", crate::resource::NodeGroupList);
    schema!("ProjectLimits", crate::resource::ProjectLimits);
    schema!("CourseLimits", crate::resource::CourseLimits);
    schema!("PutProjectLimits", crate::resource::PutProjectLimits);
    schema!("QueueQuota", crate::resource::QueueQuota);
    // M9 resource governance.
    schema!("Pool", crate::resource::Pool);
    schema!("PoolPage", Page<crate::resource::Pool>);
    schema!("UpdatePool", crate::resource::UpdatePool);
    schema!("CreatePool", crate::resource::CreatePool);
    schema!("PoolAllocation", crate::resource::PoolAllocation);
    schema!("TailnetDevice", crate::resource::TailnetDevice);
    schema!("TailnetDeviceList", crate::resource::TailnetDeviceList);
    schema!("TailnetFlowRecord", crate::resource::TailnetFlowRecord);
    schema!("TailnetFlowPage", Page<crate::resource::TailnetFlowRecord>);
    schema!("ResourceRequest", crate::resource::ResourceRequest);
    schema!("ResourceRequestPage", Page<crate::resource::ResourceRequest>);
    schema!("CreateResourceRequest", crate::resource::CreateResourceRequest);
    schema!("DecideResourceRequest", crate::resource::DecideResourceRequest);
    schema!("TemporaryGrant", crate::resource::TemporaryGrant);
    schema!("Reservation", crate::resource::Reservation);
    schema!("ReservationPage", Page<crate::resource::Reservation>);
    schema!("CreateReservation", crate::resource::CreateReservation);
    schema!("UsageExportRow", crate::resource::UsageExportRow);
    schema!("UsageExportPage", Page<crate::resource::UsageExportRow>);
    schema!("CreditAccount", crate::resource::CreditAccount);
    schema!("CreditOperation", crate::resource::BillingRow);
    schema!("CreditOperationPage", Page<crate::resource::BillingRow>);
    schema!("CreditOperationRequest", crate::resource::CreditOperationRequest);
    schema!("CreditsBatchRequest", crate::resource::CreditsBatchRequest);
    schema!("CreditsBatchResult", crate::resource::CreditsBatchResult);
    schema!("RateVersion", crate::resource::RateVersion);
    schema!("RateVersionPage", Page<crate::resource::RateVersion>);
    schema!("PublishRateVersion", crate::resource::PublishRateVersion);
    schema!("BillingSettings", crate::resource::BillingSettings);
    schema!("UpdateBillingSettings", crate::resource::UpdateBillingSettings);
    schema!("BalanceAlert", crate::resource::BalanceAlert);
    schema!("UpdateBalanceAlertThreshold", crate::resource::UpdateBalanceAlertThreshold);
    schema!("CreditEntryPage", Page<crate::resource::BillingRow>);
    schema!("UsageIntervalPage", Page<crate::resource::BillingRow>);
    schema!("ChargePage", Page<crate::resource::BillingRow>);
    schema!("PutQueueQuota", crate::resource::PutQueueQuota);
    schema!("QueueOverview", crate::resource::QueueOverview);
    schema!("ContainerProfile", crate::resource::ContainerProfile);
    schema!("OffboardSubject", crate::resource::OffboardSubject);
    schema!("OffboardReceipt", crate::resource::OffboardReceipt);
    schema!("AuthorizedEndpoint", crate::resource::AuthorizedEndpoint);
    schema!("ProjectPurge", crate::resource::ProjectPurge);
    for route in RESOURCE_ROUTES.iter().filter(|r| r.internal == internal) {
        let mut parameters = Vec::new();
        for segment in route.path.split('/') {
            if let Some(name) = segment.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
                parameters.push(
                    json!({"name":name,"in":"path","required":true,"schema":path_schema(name)}),
                );
            }
        }
        if route.list {
            parameters.push(query("cursor", json!({"type":"string"})));
            parameters.push(query(
                "limit",
                json!({"type":"integer","minimum":1,"maximum":200,"default":50}),
            ));
        }
        if ["listImages", "listAdminImages"].contains(&route.id) {
            parameters.push(query("projectId", json!({"type":"string","format":"uuid"})));
            parameters.push(query(
                "kind",
                json!({"type":"string","enum":["container","vm_disk"]}),
            ));
        }
        if route.id == "getLxcCatalog" {
            let mut kind = query(
                "kind",
                json!({"type":"string","enum":["container","vm_disk"]}),
            );
            kind["required"] = json!(true);
            parameters.push(kind);
        }
        if route.id == "listResources" {
            for name in ["projectId", "clusterId", "ownerId"] {
                parameters.push(query(name, json!({"type":"string","format":"uuid"})));
            }
            parameters.push(query(
                "kind",
                json!({"type":"string","enum":["container","vm","task","volume","network"]}),
            ));
        }
        if route.id == "updateResource" {
            for name in [
                "X-Labweaver-Expected-Generation",
                "X-Labweaver-Expected-Spec-Sha256",
            ] {
                parameters.push(json!({"name":name,"in":"header","required":false,"schema":{"type":"string"},"description":"Scenario service native preview precondition; both headers must be supplied together"}));
            }
        }
        if route.id == "getResourceLogs" {
            parameters.push(query(
                "tailLines",
                json!({"type":"integer","minimum":1,"maximum":5000,"default":200}),
            ));
        }
        if route.id == "createResourceExecution" {
            parameters.push(query(
                "waitSeconds",
                json!({"type":"integer","minimum":0,"maximum":60,"default":0}),
            ));
        }
        if route.id == "streamResourceExecutionEvents" {
            parameters.push(query("after", json!({"type":"string"})));
            parameters
                .push(json!({"name":"Last-Event-ID","in":"header","required":false,"schema":{"type":"string"}}));
        }
        if ["getResourceFiles", "putResourceFile"].contains(&route.id) {
            parameters.push(query("path", json!({"type":"string"})));
            if route.method == "get" {
                parameters.push(query(
                    "view",
                    json!({"type":"string","enum":["list","content","text"],"default":"list"}),
                ));
                parameters.push(query("cursor", json!({"type":"string"})));
                parameters.push(query(
                    "limit",
                    json!({"type":"integer","minimum":1,"maximum":200,"default":50}),
                ));
            } else {
                parameters.push(json!({"name":"If-Match","in":"header","required":false,"schema":{"type":"string"},"description":"Optional lowercase content SHA256"}));
            }
        }
        if route.method != "get"
            && !route.internal
            && !["connectTerminal", "completeProjectImageUpload", "deleteProjectImage"]
                .contains(&route.id)
            && (!route.path.starts_with("/api/v1/admin/") || route.id == "createImage")
        {
            parameters.push(json!({"name":"Idempotency-Key","in":"header","required":true,"schema":{"type":"string","minLength":1,"maxLength":128}}));
        }
        if route.if_match {
            parameters.push(
                json!({"name":"If-Match","in":"header","required":true,"schema":{"type":"string"}}),
            );
        }
        let mut response = json!({"description":"Authoritative Resource result","content":{"application/json":{"schema":{"$ref":format!("#/components/schemas/{}",route.response)}}}});
        if route.id == "getResourceFiles" {
            response["content"] = json!({"application/json":{"schema":{"oneOf":[{"$ref":"#/components/schemas/FileList"},{"$ref":"#/components/schemas/FileText"}]}},"application/octet-stream":{"schema":{"type":"string","format":"binary"}}});
        }
        if route.id == "getResourceLogs" {
            response = json!({"description":"Task container log tail","content":{"text/plain":{"schema":{"type":"string"}}}});
        }
        if route.id == "streamResourceExecutionEvents" {
            response["content"] = json!({"text/event-stream":{"schema":{"$ref":"#/components/schemas/ExecutionEvent"}}});
        }
        if route.status == 302 {
            response = json!({"description":"Fresh authenticated five-minute presign; followed object is binary","headers":{"Location":{"schema":{"type":"string","format":"uri"}}},"content":{"application/octet-stream":{"schema":{"type":"string","format":"binary"}}}});
        }
        if route.status == 204 || route.status == 101 {
            let description = match (route.method, route.id) {
                ("delete", _) => "Deleted",
                (_, "validateContainerProfile") => "Profile is valid",
                (_, "validateGrader") => "Deployed grader and release materials approved for this project",
                _ => "Authorized connection",
            };
            response = json!({"description": description});
        }
        let mut op = json!({"operationId":route.id,"tags":["Resource"],"security":[{"bearerJwt":[]}],"parameters":parameters,"responses":{route.status.to_string():response}});
        if matches!(route.id, "getNodeImpactInternal" | "getNodeDiagnosticsInternal" | "applyNodeStep" | "validateGrader") {
            op["security"] = json!([{"serviceJwt":[],"forwardedCaller":[]}]);
        } else if matches!(route.path, ARTIFACT_BACKUP_LIST | ARTIFACT_BACKUP_ITEM) {
            op["security"] = json!([{"serviceJwt":[]}]);
            op["description"] = json!("Only labweaver-artifact-backup with Resource invoke, without delegated identity. Ready, unexpired versioned artifacts only. Lists use descending artifactId and signed cursors.");
        }
        if route.id == "downloadArtifact" {
            op["responses"]["200"] = json!({"description":"Binary object returned after following the authenticated redirect","content":{"application/octet-stream":{"schema":{"type":"string","format":"binary"}}}});
        }
        if route.id == "createReservation" {
            op["description"] = json!("Register a new recurring classroom reservation. Platform administrators register approved windows; teachers submit pending requests. An existing matching request must be approved by ID, not registered again.");
        }
        if route.id == "approveReservation" {
            op["description"] = json!("Platform administrators may approve a pending reservation in an unarchived course. If-Match is the current reservation revision.");
        }
        if route.id == "cancelReservation" {
            op["description"] = json!("In an unarchived course, teachers or platform administrators may withdraw pending requests. Only platform administrators may cancel approved or active reservations. If-Match is the current revision. Cancellation preserves history and never stops student machines.");
        }
        if route.id == "createEgressPolicy" {
            op["responses"]["200"] = json!({"description":"Identical policy already existed","content":{"application/json":{"schema":{"$ref":"#/components/schemas/EgressPolicy"}}}});
        }
        if route.id == "createImage" {
            op["responses"]["200"] = json!({"description":"Replay of the same Idempotency-Key and request","content":{"application/json":{"schema":{"$ref":"#/components/schemas/CreatedImage"}}}});
        }
        if route.id == "createProjectImage" {
            op["responses"]["200"] = json!({"description":"Replay of the same Idempotency-Key and request","content":{"application/json":{"schema":{"$ref":"#/components/schemas/ImageUpload"}}}});
        }
        for status in [400, 401, 403, 404, 409, 410, 413, 422, 503] {
            op["responses"][status.to_string()] = json!({"$ref":"#/components/responses/Problem"});
        }
        if let Some(body) = route.body {
            op["requestBody"] = json!({"required":true,"content":{"application/json":{"schema":{"$ref":format!("#/components/schemas/{body}")}}}});
        }
        if route.id == "putResourceFile" {
            op["requestBody"] = json!({"required":true,"content":{"application/octet-stream":{"schema":{"type":"string","format":"binary"}}}});
        }
        if document["paths"][route.path].is_null() {
            document["paths"][route.path] = json!({});
        }
        document["paths"][route.path][route.method] = op;
    }
    Ok(())
}
fn path_schema(name: &str) -> Value {
    match name {
        "op" => {
            json!({"type":"string","enum":["piStart","piStatus","piStop","piWriterAcquire","piWriterRelease","piWriterRenew","piInput","piOutput"]})
        }
        "name" => json!({"type":"string","pattern":"^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$"}),
        "nodeName" => {
            json!({"type":"string","maxLength":253,"pattern":"^[a-z0-9]([a-z0-9.-]{0,251}[a-z0-9])?$"})
        }
        "nodeGroup" => {
            json!({"type":"string","pattern":"^[a-z0-9]([a-z0-9-]{0,30}[a-z0-9])?$"})
        }
        "builtinName" => {
            json!({"type":"string","pattern":"^[a-z0-9]([a-z0-9.-]{0,61}[a-z0-9])?$"})
        }
        "deviceId" => json!({"type":"string","pattern":"^[0-9]+$"}),
        _ => json!({"type":"string","format":"uuid"}),
    }
}
fn query(name: &str, schema: Value) -> Value {
    let mut parameter = json!({"name":name,"in":"query","required":false});
    parameter["schema"] = schema;
    parameter
}
