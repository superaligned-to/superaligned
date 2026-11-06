use super::decode_frame::{DecodeOptions, ProtocolError, decode_frame};
use super::rpc_envelope::RpcEnvelope;

pub fn encode_frame(msg: &RpcEnvelope, opts: DecodeOptions) -> Result<Vec<u8>, ProtocolError> {
    let mut bytes = serde_json::to_vec(msg).map_err(|_| ProtocolError::InvalidEnvelope)?;
    decode_frame(&bytes, opts)?;
    bytes.push(b'\n');
    Ok(bytes)
}
