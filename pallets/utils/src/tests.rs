use crate::{mock::*, ComputeScoringAuthorities, Error, Event, MetagraphSubmissionEnabled, WeightSubmissionEnabled};
use frame_support::{assert_noop, assert_ok};
use sp_core::crypto::Ss58Codec;
use sp_runtime::{AccountId32, DispatchError};

fn acc(b: u8) -> AccountId32 {
	AccountId32::new([b; 32])
}

#[test]
fn trusted_validators_are_recognised() {
	for ss58 in crate::TRUSTED_VALIDATORS {
		assert!(crate::is_trusted_validator(&AccountId32::from_ss58check(ss58).unwrap()));
	}
	assert!(!crate::is_trusted_validator(&acc(1)));
	// Anything that doesn't encode to 32 bytes is never trusted.
	assert!(!crate::is_trusted_validator(&1u64));
}

#[test]
fn submission_flags_are_root_only() {
	new_test_ext().execute_with(|| {
		assert_noop!(
			Utils::set_metagraph_submission_enabled(RuntimeOrigin::signed(acc(1)), true),
			DispatchError::BadOrigin
		);
		assert_ok!(Utils::set_metagraph_submission_enabled(RuntimeOrigin::root(), true));
		assert!(MetagraphSubmissionEnabled::<Test>::get());
		assert_ok!(Utils::set_weight_submission_enabled(RuntimeOrigin::root(), true));
		assert!(WeightSubmissionEnabled::<Test>::get());
	});
}

#[test]
fn compute_scoring_authorities_are_sorted_deduplicated_and_bounded() {
	new_test_ext().execute_with(|| {
		assert_noop!(
			Utils::set_compute_scoring_authorities(RuntimeOrigin::signed(acc(1)), vec![acc(1)]),
			DispatchError::BadOrigin
		);
		assert_noop!(
			Utils::set_compute_scoring_authorities(RuntimeOrigin::root(), vec![]),
			Error::<Test>::EmptyComputeScoringAuthorities
		);
		let too_many = (0..=crate::MAX_COMPUTE_SCORING_AUTHORITIES as u8).map(acc).collect();
		assert_noop!(
			Utils::set_compute_scoring_authorities(RuntimeOrigin::root(), too_many),
			Error::<Test>::TooManyComputeScoringAuthorities
		);

		assert_ok!(Utils::set_compute_scoring_authorities(
			RuntimeOrigin::root(),
			vec![acc(3), acc(2), acc(3)]
		));
		assert_eq!(ComputeScoringAuthorities::<Test>::get().into_inner(), vec![acc(2), acc(3)]);
		System::assert_last_event(
			Event::ComputeScoringAuthoritiesSet { authorities: vec![acc(2), acc(3)] }.into(),
		);
	});
}
