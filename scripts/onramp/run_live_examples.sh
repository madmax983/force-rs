#!/usr/bin/env bash
# Run the read-only examples in crates/force/examples/ against a real org.
#
# Every example is compiled on each PR (clippy --all-targets), but only a live
# run proves it still works end to end. This runs the ones that only read, so
# a nightly run never writes to the org. Examples that create, update or
# delete records (basic_crud, bulk_insert/update/delete, soql_mass_op,
# tooling) and ones that need extra input (ui_api: SF_RECORD_ID,
# auth_code_pkce: a browser) are compile-only.
#
# Needs SF_CLIENT_ID, SF_CLIENT_SECRET and SF_TOKEN_URL (org base URL or its
# /services/oauth2/token endpoint), the client-credentials tier of
# live-contract.yml. Skips with exit 0 when they are unset.
set -uo pipefail

if [ -z "${SF_CLIENT_ID:-}" ] || [ -z "${SF_CLIENT_SECRET:-}" ] || [ -z "${SF_TOKEN_URL:-}" ]; then
    echo "SKIP: SF_CLIENT_ID / SF_CLIENT_SECRET / SF_TOKEN_URL not set; live example run skipped."
    exit 0
fi

base="${SF_TOKEN_URL%/}"
base="${base%/services/oauth2/token}"
export SF_MY_DOMAIN_URL="$base"
# data_dictionary and generate_struct read the SALESFORCE_* names.
export SALESFORCE_CLIENT_ID="$SF_CLIENT_ID"
export SALESFORCE_CLIENT_SECRET="$SF_CLIENT_SECRET"
export SALESFORCE_MY_DOMAIN_URL="$base"
# Examples with an offline fallback (generate_struct) fail instead of using it.
export FORCE_EXAMPLES_STRICT=1

EXAMPLES=(
    org_limits
    describe
    soql_query
    typed_query
    dynamic_query
    search
    query_plan
    graphql
    bulk_query
    data_dictionary
    generate_struct
)

cargo build -p force --all-features --examples --quiet || exit 1

failed=()
for ex in "${EXAMPLES[@]}"; do
    echo "::group::example ${ex}"
    # The repo and its Action logs are public, and example output (stdout and
    # error messages alike) can carry org records. Log only name and exit
    # status; rerun the failing example locally to see why.
    timeout 180 cargo run -p force --all-features --quiet --example "$ex" >/dev/null 2>&1
    status=$?
    if [ "$status" -eq 0 ]; then
        echo "PASS ${ex}"
    else
        echo "FAIL ${ex} (exit ${status}; rerun locally: cargo run -p force --all-features --example ${ex})"
        failed+=("$ex")
    fi
    echo "::endgroup::"
done

echo "Ran ${#EXAMPLES[@]} read-only example(s) live: ${#failed[@]} failed ${failed[*]:-}"
[ ${#failed[@]} -eq 0 ]
