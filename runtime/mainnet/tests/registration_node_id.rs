//! A coldkey registration is stored under `node_id`, so `node_id` must name the peer id the
//! node signature just proved: either the raw peer id bytes or their base58 string.

use frame_support::assert_noop;
use hippius_mainnet_runtime::{AccountId, Registration, Runtime, RuntimeOrigin, System};
use pallet_registration::{Libp2pKeyType, NodeType, RegisterChallenge};
use parity_scale_codec::Encode;
use sp_core::{blake2_256, ed25519, Pair, H256};
use sp_runtime::{AccountId32, BuildStorage};

type Pallet = pallet_registration::Pallet<Runtime>;

fn new_test_ext() -> sp_io::TestExternalities {
	let t = frame_system::GenesisConfig::<Runtime>::default().build_storage().unwrap();
	let mut ext = sp_io::TestExternalities::new(t);
	ext.execute_with(|| System::set_block_number(1_000));
	ext
}

fn peer_id(public: &[u8]) -> Vec<u8> {
	[&[0x00, 0x24, 0x08, 0x01, 0x12, 0x20][..], public].concat()
}

/// Calls `register_node_with_coldkey` with a valid challenge and node signature for a fresh
/// ed25519 node key, stored under `node_id`.
fn register(node_id: impl Fn(&[u8]) -> Vec<u8>) -> sp_runtime::DispatchResultWithInfo<frame_support::dispatch::PostDispatchInfo> {
	let owner: AccountId = AccountId32::new([5; 32]);
	let node = ed25519::Pair::from_seed(&[9; 32]);
	let peer = peer_id(node.public().as_ref());
	let challenge = RegisterChallenge::<AccountId, u64> {
		domain: *b"HIPPIUS::REGISTER::v1\0\0\0",
		genesis_hash: System::block_hash(0).into(),
		account: owner.clone(),
		node_id_hash: H256(blake2_256(&peer)),
		ipfs_peer_id_hash: H256::zero(),
		block_number: 1,
		nonce: [1; 32],
		expires_at: 2_000,
	}
	.encode();
	let sig = node.sign(&challenge);
	Registration::register_node_with_coldkey(
		RuntimeOrigin::signed(owner.clone()),
		NodeType::StorageMiner,
		node_id(&peer),
		false,
		owner,
		Libp2pKeyType::Ed25519,
		node.public().0.to_vec(),
		sig.0.to_vec(),
		challenge,
		peer,
	)
}

#[test]
fn base58_matches_libp2p() {
	// A live mainnet peer id and its raw bytes.
	let raw = hex_literal::hex!("0024080112209c2c51bac500aad0d1eaefe0c0bdc3d6eb49455250499cedaf8ae6d21d596d3c");
	assert!(Pallet::node_id_matches_peer_id(b"12D3KooWLKzxyKq6fmBw15NBAETXunNf74KfCcBsVSiWW9gpNDsZ", &raw));
	assert!(Pallet::node_id_matches_peer_id(&raw, &raw));
	assert!(!Pallet::node_id_matches_peer_id(b"12D3KooWLKzxyKq6fmBw15NBAETXunNf74KfCcBsVSiWW9gpNDsa", &raw));
	assert!(!Pallet::node_id_matches_peer_id(b"someone-elses-node", &raw));
}

#[test]
fn a_registration_under_another_node_id_is_refused() {
	new_test_ext().execute_with(|| {
		assert_noop!(
			register(|_| b"12D3KooWLKzxyKq6fmBw15NBAETXunNf74KfCcBsVSiWW9gpNDsZ".to_vec()),
			pallet_registration::Error::<Runtime>::NodeIdMismatch
		);
	});
}

#[test]
fn the_proven_peer_id_in_either_form_passes_the_check() {
	new_test_ext().execute_with(|| {
		// The registration then stops at the metagraph check, past the node id check.
		for form in [|p: &[u8]| p.to_vec(), |p: &[u8]| bs58(p)] {
			assert_noop!(register(form), pallet_registration::Error::<Runtime>::NodeNotInUids);
		}
	});
}

fn node_peer() -> Vec<u8> {
	peer_id(ed25519::Pair::from_seed(&[9; 32]).public().as_ref())
}

#[test]
fn a_peer_registered_in_one_form_cannot_register_again_in_the_other() {
	for (stored, submitted) in [(node_peer(), bs58(&node_peer())), (bs58(&node_peer()), node_peer())] {
		new_test_ext().execute_with(|| {
			pallet_registration::ColdkeyNodeRegistrationV2::<Runtime>::insert(
				&stored,
				Some(pallet_registration::ColdkeyNodeInfoLite {
					node_id: stored.clone(),
					node_type: NodeType::StorageMiner,
					status: pallet_registration::Status::Online,
					registered_at: 1u64,
					owner: AccountId32::new([6; 32]),
				}),
			);
			let submitted = submitted.clone();
			assert_noop!(
				register(move |_| submitted.clone()),
				pallet_registration::Error::<Runtime>::NodeAlreadyRegistered
			);
		});
	}
}

#[test]
fn the_cooldown_applies_to_the_peer_whichever_form_it_was_deregistered_under() {
	for (stored, submitted) in [(node_peer(), bs58(&node_peer())), (bs58(&node_peer()), node_peer())] {
		new_test_ext().execute_with(|| {
			pallet_registration::NodeLastDeregisteredAt::<Runtime>::insert(&stored, 1_000u64);
			let submitted = submitted.clone();
			assert_noop!(
				register(move |_| submitted.clone()),
				pallet_registration::Error::<Runtime>::NodeCooldownPeriodNotExpired
			);
		});
	}
}

fn bs58(input: &[u8]) -> Vec<u8> {
	// Independent reference: big-integer division, most significant digit first.
	const A: &[u8] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
	let mut num: Vec<u8> = input.to_vec();
	let mut out = Vec::new();
	while num.iter().any(|b| *b != 0) {
		let mut rem = 0u32;
		for b in num.iter_mut() {
			let cur = (rem << 8) | *b as u32;
			*b = (cur / 58) as u8;
			rem = cur % 58;
		}
		out.push(A[rem as usize]);
	}
	out.extend(input.iter().take_while(|b| **b == 0).map(|_| b'1'));
	out.reverse();
	out
}
