//! Registration revenue is split at era end without dropping the pot below the existential
//! deposit, so every transfer succeeds.

use crate::{AccountId, Balances, MarketplaceRewardPayout, Runtime};
use frame_support::traits::Currency;
use pallet_staking::EraPayout;
use sp_core::crypto::Ss58Codec;
use sp_runtime::BuildStorage;

#[test]
fn registration_revenue_split_keeps_the_pot_alive() {
	let t = frame_system::GenesisConfig::<Runtime>::default().build_storage().unwrap();
	sp_io::TestExternalities::new(t).execute_with(|| {
		let ed = Balances::minimum_balance();
		let pot = pallet_registration::Pallet::<Runtime>::account_id();
		let validator = AccountId::new([3; 32]);
		let recipient =
			AccountId::from_ss58check("5GEudEYMVWJr64Y3599urXfG1tg4u7iNFWmBYZUET2YTdPkn").unwrap();
		pallet_session::Validators::<Runtime>::put(vec![validator.clone()]);
		let _ = Balances::deposit_creating(&pot, ed + 1_000_000);

		MarketplaceRewardPayout::era_payout(0, 0, 0);

		assert_eq!(Balances::free_balance(&recipient), 500_000);
		assert_eq!(Balances::free_balance(&validator), 500_000);
		assert_eq!(Balances::free_balance(&pot), ed);
	});
}
