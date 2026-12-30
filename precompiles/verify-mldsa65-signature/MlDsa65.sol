pragma solidity ^0.8.0;

/// @dev The MlDsa65 contract's address.
address constant ML_DSA_65_ADDRESS = 0x0000000000000000000000000000000000000827;

/**
 * @title Verify ML-DSA-65 (FIPS 204) post-quantum signatures.
 * @dev Costs about 36,520 gas per call plus 1 gas per 2.4 bytes of calldata (key,
 *      signature, message, context and ABI encoding; `verify_gas` in the precompile
 *      crate), about 38,900 gas for a short message. Charged before the input is decoded.
 *
 *      Integrators: the context is whatever the caller passes, including the chain's own
 *      `hippius/pq/tx/v1` and `hippius/pq/bind/v1`, and every bound account's transaction
 *      signatures are public on-chain. Never accept a caller-supplied (message, context) pair
 *      as consent. Pin your own context string in the contract (e.g. "myapp/v1") and put your
 *      own domain (chain id, contract address) and a nonce in the message, so a signature made
 *      for anything else can't verify for you.
 */
interface IMlDsa65 {
    /**
     * @dev Verify an ML-DSA-65 signature.
     * @param public_key The 1952-byte public key. Longer reverts.
     * @param signature The 3309-byte signature. Longer reverts.
     * @param message The signed message (the whole message, not a hash of it), at most
     *        131,072 bytes (128 KiB). Longer reverts.
     * @param context The FIPS 204 context string, at most 255 bytes (empty for none).
     *        Longer reverts.
     * @return True if the signature is valid. A shorter-than-required key or signature,
     *         or one that doesn't verify, returns false (and still costs the full gas).
     *         Contracts forwarding untrusted input should check the lengths first if a
     *         revert would be a problem.
     */
    function verify(
        bytes calldata public_key,
        bytes calldata signature,
        bytes calldata message,
        bytes calldata context
    ) external view returns (bool);
}
