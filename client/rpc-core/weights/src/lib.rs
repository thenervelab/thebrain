pub use jsonrpsee::{core::RpcResult, proc_macros::rpc};
pub mod types;
pub use crate::types::{
	SubmitHardwareParams, SubmitMetricsParams, SubmitRankingsParams, SubmitWeightsParams,
};

/// Net rpc interface.
#[rpc(server)]
pub trait WeightsInfoApi {
	/// Builds a Bittensor `set_weights` extrinsic (for finney), signed with the node's `hips`
	/// sr25519 key. Not affected by Hippius PQ binding.
	#[method(name = "submit_weights")]
	fn submit_weights(&self, params: SubmitWeightsParams) -> String;

	/// Classical sr25519 signing with the node's `hips` key. The runtime's offchain workers no
	/// longer use this (they sign through `CreateSignedTransaction`, ML-DSA-65 once bound): an
	/// extrinsic built here is rejected once the `hips` account binds a PQ key.
	#[method(name = "submit_hardware")]
	fn submit_hardware(&self, params: SubmitHardwareParams) -> String;

	/// Classical sr25519 signing with the node's `hips` key. The runtime's offchain workers no
	/// longer use this (they sign through `CreateSignedTransaction`, ML-DSA-65 once bound): an
	/// extrinsic built here is rejected once the `hips` account binds a PQ key.
	#[method(name = "submit_metrics")]
	fn submit_metrics(&self, params: SubmitMetricsParams) -> String;

	/// Classical sr25519 signing with the node's `hips` key. The runtime's offchain workers no
	/// longer use this (they sign through `CreateSignedTransaction`, ML-DSA-65 once bound): an
	/// extrinsic built here is rejected once the `hips` account binds a PQ key.
	#[method(name = "submit_rankings")]
	fn submit_rankings(&self, params: SubmitRankingsParams) -> String;
}
