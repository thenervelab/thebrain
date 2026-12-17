//! The Bittensor `set_weights` extrinsic the bittensor offchain worker now signs itself
//! (pallet_bittensor::set_weights), formerly built by the node's `submit_weights` RPC.

use parity_scale_codec::{Compact, Decode, Encode};
use pallet_bittensor::set_weights::{self, Chain, HIPS};
use sp_core::sr25519;
use sp_keystore::{testing::MemoryKeystore, Keystore, KeystoreExt};
use sp_runtime::traits::Verify;

fn chain() -> Chain {
	Chain { spec_version: 247, transaction_version: 3, genesis_hash: [9; 32], nonce: 5 }
}

#[test]
fn set_weights_is_signed_with_the_hips_key_in_the_old_layout() {
	let keystore = MemoryKeystore::new();
	let key = keystore.sr25519_generate_new(HIPS, Some("//Alice")).unwrap();
	let mut ext = sp_io::TestExternalities::default();
	ext.register_extension(KeystoreExt::new(keystore));
	ext.execute_with(|| {
		let call = set_weights::call(42, &[1, 2], &[100, 200], 7);
		// Pallet 7, call 0, then (netuid, dests, weights, version_key).
		assert_eq!(call, (7u8, 0u8, 42u16, vec![1u16, 2], vec![100u16, 200], 7u64).encode());

		let xt = set_weights::sign(&call, |k| {
			assert_eq!(*k, key);
			Some(chain())
		})
		.unwrap();

		// Length prefix, then: signed v4, MultiAddress::Id, MultiSignature::Sr25519, immortal
		// era, nonce, tip 0, metadata-hash mode 0, call.
		let (len, body) = {
			let mut input = &xt[..];
			let len = <Compact<u32> as Decode>::decode(&mut input).unwrap().0;
			(len, input)
		};
		assert_eq!(len as usize, body.len());
		assert_eq!(body[0], 0x84);
		assert_eq!(body[1], 0x00);
		assert_eq!(&body[2..34], AsRef::<[u8]>::as_ref(&key));
		assert_eq!(body[34], 0x01);
		let signature = sr25519::Signature::from_raw(body[35..99].try_into().unwrap());
		assert_eq!(&body[99..], &[(0u8, Compact(5u64), Compact(0u128), 0u8).encode(), call.clone()].concat()[..]);

		// Over call ‖ extra ‖ (spec, tx version, genesis, genesis, no metadata hash).
		let payload = set_weights::signing_payload(&call, &chain());
		assert_eq!(
			payload,
			[
				call.clone(),
				(0u8, Compact(5u64), Compact(0u128), 0u8).encode(),
				(247u32, 3u32, [9u8; 32], [9u8; 32], Option::<[u8; 32]>::None).encode()
			]
			.concat()
		);
		assert!(signature.verify(&payload[..], &key));
	});
}

#[test]
fn a_long_payload_is_signed_hashed() {
	let call = set_weights::call(42, &[1; 200], &[2; 200], 7);
	let payload = set_weights::signing_payload(&call, &chain());
	assert_eq!(payload.len(), 32);
}

#[test]
fn no_hips_key_no_extrinsic() {
	let mut ext = sp_io::TestExternalities::default();
	ext.register_extension(KeystoreExt::new(MemoryKeystore::new()));
	ext.execute_with(|| {
		assert!(set_weights::sign(&set_weights::call(1, &[1], &[1], 1), |_| Some(chain())).is_none());
	});
}
