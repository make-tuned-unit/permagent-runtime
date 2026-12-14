// SPDX-License-Identifier: Apache-2.0
pragma solidity 0.8.30;

/// Local-EVM research contract. Clients pin the trusted issuer out of band.
contract MeshCheckpoint {
    struct Checkpoint {
        uint64 revision;
        bytes32 root;
    }

    mapping(address issuer => Checkpoint) public latest;
    event Advanced(address indexed issuer, uint64 indexed revision, bytes32 previous, bytes32 root);

    error StaleCheckpoint();
    error InvalidRoot();

    function advance(uint64 expectedRevision, bytes32 expectedRoot, bytes32 nextRoot) external {
        Checkpoint storage checkpoint = latest[msg.sender];
        if (checkpoint.revision != expectedRevision || checkpoint.root != expectedRoot) {
            revert StaleCheckpoint();
        }
        if (nextRoot == bytes32(0) || nextRoot == expectedRoot) revert InvalidRoot();
        checkpoint.revision += 1;
        checkpoint.root = nextRoot;
        emit Advanced(msg.sender, checkpoint.revision, expectedRoot, nextRoot);
    }
}
