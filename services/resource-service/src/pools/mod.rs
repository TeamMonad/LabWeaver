//! Resource pools (M9.1). A platform pool and an organization pool account by
//! allocated ceiling: child pool ceilings plus project ceilings may not exceed the
//! pool's own ceiling, and allocation and the check happen in one transaction that
//! locks pools in ascending id order. A course pool accounts by what is running in
//! the course's student projects and queues starts beyond its concurrency cap.
//!
//! Lowering a ceiling below what is already allocated is allowed: the pool is marked
//! overcommitted and only new allocations are refused; nothing already allocated is
//! taken back.
use crate::{Error, api::ApiState, identity::Actor};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use contracts::resource::{
    CreatePool, Pool, PoolAllocation, PoolKind, RequestedResources, ReserveProject, UpdatePool,
};
use persistence::{
    Domain, MutationJson,
    mutation::{self, MutationDecision, MutationRequest, MutationResponse},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Row, Transaction};
use std::sync::{Arc, Once};
use time::{OffsetDateTime, Time, UtcOffset};
use uuid::Uuid;

pub mod course_limits;

mod api;
mod reserve;
mod windows;
pub use api::*;
pub use reserve::*;
pub use windows::*;
use api::quantities_json;
use reserve::{allocated_in, ceiling_of, lock_pools, pool_chain};
/// The concurrency cap a course pool enforces on running student environments.
pub const COURSE_CONCURRENCY_CAP: i32 = 100;

fn pool_from(row: &sqlx::postgres::PgRow) -> Result<Pool, Error> {
    let created_at: time::OffsetDateTime = row.try_get("created_at")?;
    let updated_at: time::OffsetDateTime = row.try_get("updated_at")?;
    Ok(Pool {
        id: row.try_get("id")?,
        kind: match row.try_get::<String, _>("kind")?.as_str() {
            "platform" => PoolKind::Platform,
            "organization" => PoolKind::Organization,
            _ => PoolKind::Course,
        },
        owner_id: row.try_get("owner_id")?,
        parent_pool_id: row.try_get("parent_pool_id")?,
        cpu: row.try_get("cpu")?,
        memory: row.try_get("memory")?,
        storage_gib: row.try_get("storage_gib")?,
        gpu: row.try_get("gpu")?,
        vm_count: row.try_get("vm_count")?,
        credits_account_project_id: row.try_get("credits_account_project_id")?,
        overcommitted: row.try_get("overcommitted")?,
        revision: row.try_get("revision")?,
        created_at: crate::timestamp(created_at)?,
        updated_at: crate::timestamp(updated_at)?,
    })
}

const POOL_COLUMNS: &str = "id,kind,owner_id,parent_pool_id,cpu,memory,storage_gib,gpu,vm_count,credits_account_project_id,overcommitted,revision,created_at,updated_at";

/// Parse a Kubernetes quantity into a comparable number of milli-units so ceilings
/// and allocations can be summed. CPU is in millicores, memory in bytes, GPU in
/// whole devices (its own text keeps the device name).
pub(crate) fn cpu_milli(value: &str) -> Result<i64, Error> {
    if !crate::profile::valid_quantity(value, false) {
        return Err(Error::invalid("Invalid CPU quantity"));
    }
    let trimmed = value.trim();
    let (number, scale) = match trimmed.strip_suffix('m') {
        Some(rest) => (rest, 1_i64),
        None => (trimmed, 1000_i64),
    };
    let parsed: f64 = number
        .parse()
        .map_err(|_| Error::invalid("Invalid CPU quantity"))?;
    if !parsed.is_finite() || parsed < 0.0 {
        return Err(Error::invalid("Invalid CPU quantity"));
    }
    Ok((parsed * scale as f64).round() as i64)
}

pub(crate) fn memory_bytes(value: &str) -> Result<i64, Error> {
    if !crate::profile::valid_quantity(value, true) {
        return Err(Error::invalid("Invalid memory quantity"));
    }
    let trimmed = value.trim();
    let suffixes: [(&str, f64); 10] = [
        ("Ki", 1024.0),
        ("Mi", 1024.0 * 1024.0),
        ("Gi", 1024.0 * 1024.0 * 1024.0),
        ("Ti", 1024.0_f64.powi(4)),
        ("K", 1e3),
        ("M", 1e6),
        ("G", 1e9),
        ("T", 1e12),
        ("k", 1e3),
        ("", 1.0),
    ];
    for (suffix, scale) in suffixes {
        if let Some(rest) = trimmed.strip_suffix(suffix) {
            let parsed: f64 = rest
                .trim()
                .parse()
                .map_err(|_| Error::invalid("Invalid memory quantity"))?;
            if !parsed.is_finite() || parsed < 0.0 {
                return Err(Error::invalid("Invalid memory quantity"));
            }
            return Ok((parsed * scale).round() as i64);
        }
    }
    Err(Error::invalid("Invalid memory quantity"))
}

fn gpu_count(value: &str) -> Result<i64, Error> {
    let parsed: i64 = value
        .trim()
        .parse()
        .map_err(|_| Error::invalid("Invalid GPU quantity"))?;
    if parsed < 0 {
        return Err(Error::invalid("Invalid GPU quantity"));
    }
    Ok(parsed)
}

/// A comparable form of a ceiling or an allocation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Quantities {
    pub cpu_milli: i64,
    pub memory_bytes: i64,
    pub storage_gib: i64,
    pub gpu: i64,
    pub vm_count: i64,
}

impl Quantities {
    pub fn parse(
        cpu: &str,
        memory: &str,
        storage_gib: i64,
        gpu: &str,
        vm_count: i64,
    ) -> Result<Self, Error> {
        Ok(Self {
            cpu_milli: if matches!(cpu, "0" | "0m") { 0 } else { cpu_milli(cpu)? },
            memory_bytes: if memory == "0" { 0 } else { memory_bytes(memory)? },
            storage_gib,
            gpu: gpu_count(gpu)?,
            vm_count,
        })
    }

    pub fn from_requested(requested: &RequestedResources) -> Result<Self, Error> {
        Ok(Self {
            cpu_milli: requested.cpu.as_deref().map(cpu_milli).transpose()?.unwrap_or(0),
            memory_bytes: requested
                .memory
                .as_deref()
                .map(memory_bytes)
                .transpose()?
                .unwrap_or(0),
            storage_gib: requested.storage_gib.unwrap_or(0),
            gpu: requested.gpu.as_deref().map(gpu_count).transpose()?.unwrap_or(0),
            vm_count: i64::from(requested.vm_count.unwrap_or(0)),
        })
    }

    pub fn add(&self, other: &Self) -> Self {
        Self {
            cpu_milli: self.cpu_milli + other.cpu_milli,
            memory_bytes: self.memory_bytes + other.memory_bytes,
            storage_gib: self.storage_gib + other.storage_gib,
            gpu: self.gpu + other.gpu,
            vm_count: self.vm_count + other.vm_count,
        }
    }

    /// Every dimension must fit; an equal value fits.
    pub fn fits_within(&self, ceiling: &Self) -> bool {
        self.cpu_milli <= ceiling.cpu_milli
            && self.memory_bytes <= ceiling.memory_bytes
            && self.storage_gib <= ceiling.storage_gib
            && self.gpu <= ceiling.gpu
            && self.vm_count <= ceiling.vm_count
    }
}

