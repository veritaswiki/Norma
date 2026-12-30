#!/usr/bin/env bash
# An opt-in local integration test only. Never use a real store or keyring here.
set -euo pipefail
umask 077
cd -P "$(dirname "$0")/.."
bin=${NORMA_BIN:-"$PWD/target/release/norma"}
[[ -x $bin ]] || { echo "Build norma_cli.main first" >&2; exit 1; }
scratch=$(mktemp -d)
export HOME="$scratch" GNUPGHOME="$scratch/gnupg"
cleanup_test_keys() {
    for keyring in "$scratch/sender" "$scratch/receiver"; do
        gpgconf --homedir "$keyring" --kill gpg-agent || true
    done
    rm -rf -- "$scratch"
}
trap cleanup_test_keys EXIT
mkdir "$scratch"/{sender,receiver,src,dst,gnupg}
if ! gpg --no-options --dump-options | grep -Fx -- --assert-signer >/dev/null; then
    echo "This test requires GnuPG with --assert-signer" >&2
    exit 1
fi
test_gpg() {
    gpg --homedir "$scratch/$1" --no-options --batch --quiet --no-tty \
        --no-auto-key-retrieve --no-auto-key-locate --pinentry-mode loopback --passphrase '' "${@:2}"
}
test_key() {
    test_gpg "$1" --quick-generate-key "Norma fixture <$1@example.invalid>" ed25519 sign 1d
    test_gpg "$1" --with-colons --list-secret-keys | awk -F: '$1 == "fpr" {print $10}'
}
source_store() { "$bin" --data-dir "$scratch/src" --json "$@"; }
target_store() { "$bin" --data-dir "$scratch/dst" --json "$@"; }

sender=$(test_key sender)
receiver=$(test_key receiver)
[[ $sender =~ ^[0-9A-F]{40}$ && $receiver =~ ^[0-9A-F]{40}$ && $sender != "$receiver" ]]
test_gpg receiver --quick-add-key "$receiver" cv25519 encr 1d
test_gpg sender --export "$sender" | test_gpg receiver --import
test_gpg receiver --export "$receiver" | test_gpg sender --import
# This test generated both keys and got the fingerprints directly.
test_gpg sender --quick-lsign-key "$receiver" >/dev/null
test_gpg receiver --quick-lsign-key "$sender" >/dev/null

source_store claim --space shared --slot svc.port --value 9090 >/dev/null
source_store claim --space private --slot svc.port --value 9999 >/dev/null
bid=$(source_store claim --space shared --slot build.log --kind blob --hint log \
    --blob-data 'demo artifact' | jq -er '.claim.blobs[0]')
target_store claim --space shared --slot svc.port --value 7070 >/dev/null
source_store admin export --space shared --out - |
    test_gpg sender --local-user "$sender" --recipient "$receiver" --sign --encrypt > "$scratch/signed.gpg"
source_store admin export --space shared --out - |
    test_gpg sender --recipient "$receiver" --encrypt > "$scratch/unsigned.gpg"
source_store admin export --space shared --out - |
    test_gpg sender --local-user "$sender" --sign > "$scratch/clear.gpg"

# Do not pipe plaintext directly to a writer. Check the exit status and the
# decryption status before letting even the read-only validator see the file.
open_transfer() {
    test_gpg receiver --assert-signer "$1" --status-fd 3 --decrypt "$2" \
        3>"$scratch/status" >"$scratch/received.jsonl" &&
        grep -Fx '[GNUPG:] DECRYPTION_OKAY' "$scratch/status" >/dev/null
}
if open_transfer "$receiver" "$scratch/signed.gpg" 2>"$scratch/rejected"; then
    echo "Unexpected signer accepted" >&2
    exit 1
fi
if open_transfer "$sender" "$scratch/unsigned.gpg" 2>"$scratch/rejected"; then
    echo "Unsigned data accepted" >&2
    exit 1
fi
if open_transfer "$sender" "$scratch/clear.gpg" 2>"$scratch/rejected"; then
    echo "Unencrypted data accepted" >&2
    exit 1
fi
open_transfer "$sender" "$scratch/signed.gpg"
target_store admin import "$scratch/received.jsonl" --space shared --verify-only |
    jq -e '.verify_only and .claims_imported == 2 and .head_seq == 1' >/dev/null
target_store admin sync "$scratch/received.jsonl" --space shared |
    jq -e '.merged_added == 2 and .blobs_synced == 1 and .contested_slots == 1' >/dev/null
target_store admin sync "$scratch/received.jsonl" --space shared |
    jq -e '.merged_added == 0 and .blobs_synced == 0 and .head_seq == 3' >/dev/null
target_store deref "$bid" | jq -e '.blobs[0].text_utf8 == "demo artifact"' >/dev/null
target_store inspect | jq -e '.spaces == ["shared"] and .total_claims == 3' >/dev/null
echo "Offline exchange passed (expected signer, unsigned rejection, scoped merge, conflict, blob, replay)"
