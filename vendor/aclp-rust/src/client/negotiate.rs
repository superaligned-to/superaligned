use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

use super::auth_requirement::AuthRequirement;
use super::contract::{
    ConfigurationError, ConnectError, ConnectionError, InitializeOffer, duration, requirements_met,
};
use super::fresh_id;
use crate::protocol::{
    Id, InitializeParams, InitializeResult, JsonRpcVersion, Limits, Manifest, Method,
    NegotiatedConnection, RpcEnvelope, RpcRequest,
};
use crate::stdio::{MessageTransport, SendResult, TransportLimits};

pub(crate) fn prepare_offer(
    manifest: &Manifest,
    offer: InitializeOffer,
) -> Result<InitializeParams, ConfigurationError> {
    manifest
        .validate()
        .map_err(|_| ConfigurationError::InvalidConfiguration)?;
    let params = offer.into_params(fresh_id());
    params
        .validate()
        .map_err(|_| ConfigurationError::InvalidConfiguration)?;

    if !requirements_met(
        manifest,
        &params.capabilities.boundaries,
        &params.capabilities.profiles,
    ) {
        return Err(ConfigurationError::UnsupportedRequirements);
    }

    Ok(params)
}

pub(crate) async fn negotiate(
    manifest: &Manifest,
    transport: &mut MessageTransport,
    params: &InitializeParams,
    timeout: Duration,
) -> Result<NegotiatedConnection, ConnectError> {
    let timeout = duration(timeout)?;
    let id = fresh_id();
    let res = match send_initialize(transport, &id, params) {
        Ok(()) => tokio::time::timeout(timeout, read_result(manifest, transport, params, &id))
            .await
            .unwrap_or(Err(ConnectionError::InitializeTimeout)),
        Err(err) => Err(err),
    };

    if res.is_err() {
        transport.close().await;
    }

    Ok(res?)
}

fn send_initialize(
    transport: &MessageTransport,
    id: &Id,
    params: &InitializeParams,
) -> Result<(), ConnectionError> {
    let params = serde_json::to_value(params).map_err(|_| ConnectionError::InvalidInitialize)?;
    let msg = RpcEnvelope::Request(RpcRequest {
        jsonrpc: JsonRpcVersion::V2,
        id: id.clone(),
        method: Method::Initialize.as_str().to_owned(),
        params: Some(params),
    });

    match transport.send(&msg) {
        Ok(SendResult::Queued) => Ok(()),
        Ok(SendResult::Dropped(_)) => Err(ConnectionError::TransportClosed),
        Err(_) => Err(ConnectionError::InvalidInitialize),
    }
}

async fn read_result(
    manifest: &Manifest,
    transport: &mut MessageTransport,
    params: &InitializeParams,
    id: &Id,
) -> Result<NegotiatedConnection, ConnectionError> {
    let Some(frame) = transport.recv().await else {
        return Err(ConnectionError::TransportClosed);
    };

    match frame.message {
        RpcEnvelope::Error(res) if res.id.as_ref() == Some(id) => {
            match AuthRequirement::from_error(&res.error) {
                Some(requirement) => Err(ConnectionError::AuthRequired(requirement)),
                None => Err(ConnectionError::InvalidInitialize),
            }
        }
        RpcEnvelope::Success(res) if &res.id == id => {
            let conn =
                accept(manifest, params, &res.result).ok_or(ConnectionError::InvalidNegotiation)?;
            let max_frame_bytes = usize::try_from(conn.limits.max_frame_bytes.get())
                .map_err(|_| ConnectionError::InvalidNegotiation)?;
            transport
                .set_limits(TransportLimits { max_frame_bytes })
                .map_err(|_| ConnectionError::InvalidNegotiation)?;
            Ok(conn)
        }
        _ => Err(ConnectionError::InvalidInitialize),
    }
}

fn accept(
    manifest: &Manifest,
    params: &InitializeParams,
    result: &Value,
) -> Option<NegotiatedConnection> {
    let result = InitializeResult::deserialize(result).ok()?;
    let offered = &params.capabilities;
    let valid = params.versions.contains(&result.version)
        && result.server.id == manifest.server.id
        && requirements_met(manifest, &offered.boundaries, &result.profiles)
        && result.profiles.iter().all(|p| offered.profiles.contains(p));

    if !valid {
        return None;
    }

    Some(NegotiatedConnection {
        connection_id: params.connection_id.clone(),
        installation_id: params.installation_id.clone(),
        version: result.version.into(),
        server: result.server,
        grants: params.grants.clone(),
        boundaries: offered.boundaries.clone(),
        profiles: result.profiles,
        limits: Limits {
            max_frame_bytes: params
                .limits
                .max_frame_bytes
                .min(result.limits.max_frame_bytes),
            max_inflight_resolves: params
                .limits
                .max_inflight_resolves
                .min(result.limits.max_inflight_resolves),
        },
        residency: offered.residency,
    })
}
