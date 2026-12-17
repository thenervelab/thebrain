use crate as pallet_utils;
use frame_support::{derive_impl, parameter_types};
use sp_runtime::{AccountId32, BuildStorage};

type Block = frame_system::mocking::MockBlock<Test>;

frame_support::construct_runtime!(
	pub enum Test {
		System: frame_system,
		Utils: pallet_utils,
	}
);

#[derive_impl(frame_system::config_preludes::TestDefaultConfig)]
impl frame_system::Config for Test {
	type Block = Block;
	type AccountId = AccountId32;
	type Lookup = sp_runtime::traits::IdentityLookup<AccountId32>;
}

parameter_types! {
	pub const LocalRpcUrl: &'static str = "http://127.0.0.1:9944";
	pub const RpcMethod: &'static str = "system_localPeerId";
}

impl pallet_utils::Config for Test {
	type RuntimeEvent = RuntimeEvent;
	type LocalRpcUrl = LocalRpcUrl;
	type RpcMethod = RpcMethod;
}

pub fn new_test_ext() -> sp_io::TestExternalities {
	let t = frame_system::GenesisConfig::<Test>::default().build_storage().unwrap();
	let mut ext = sp_io::TestExternalities::new(t);
	ext.execute_with(|| System::set_block_number(1));
	ext
}
