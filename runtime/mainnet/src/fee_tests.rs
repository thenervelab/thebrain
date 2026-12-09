//! Checks that transaction length is charged per byte.

use crate::{TransactionByteFee, TransactionPayment};
use frame_support::dispatch::{DispatchClass, DispatchInfo, Pays};
use frame_support::weights::Weight;

fn info(pays_fee: Pays) -> DispatchInfo {
	DispatchInfo { weight: Weight::from_parts(1_000_000, 0), class: DispatchClass::Normal, pays_fee }
}

#[test]
fn length_is_charged_per_byte() {
	sp_io::TestExternalities::default().execute_with(|| {
		let small = TransactionPayment::compute_fee(150, &info(Pays::Yes), 0);
		let large = TransactionPayment::compute_fee(5_400, &info(Pays::Yes), 0);
		// Same weight, so the difference is purely the length fee.
		assert_eq!(large - small, (5_400 - 150) * TransactionByteFee::get());
		assert!(small >= 150 * TransactionByteFee::get());
	});
}

#[test]
fn fee_free_calls_stay_free() {
	sp_io::TestExternalities::default().execute_with(|| {
		assert_eq!(TransactionPayment::compute_fee(5_400, &info(Pays::No), 0), 0);
	});
}

#[test]
fn byte_fee_is_half_a_microunit() {
	assert_eq!(TransactionByteFee::get(), crate::MICROUNIT / 2);
}
