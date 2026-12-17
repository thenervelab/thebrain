pub use jsonrpsee::{core::RpcResult, proc_macros::rpc};
pub mod types;
pub use crate::types::SubmitWeightsParams;

/// Net rpc interface.
#[rpc(server)]
pub trait WeightsInfoApi {
	/// Builds a Bittensor `set_weights` extrinsic (for finney), signed with the node's `hips`
	/// sr25519 key. Not affected by Hippius PQ binding.
	#[method(name = "submit_weights")]
	fn submit_weights(&self, params: SubmitWeightsParams) -> String;
}
