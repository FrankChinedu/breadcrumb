#!/bin/sh
# One-command demo: builds Breadcrumb, makes a throwaway git repo with a few
# notes, turns on the push gate, and opens the live board.
#
# Nothing touches your real notes: everything lives in a temp folder
# (BREADCRUMB_HOME), which is printed at the end so you can poke at it.
set -eu

cd "$(dirname "$0")/.."
echo "==> building (first build takes about a minute)"
cargo build --release --quiet
BC="$PWD/target/release/breadcrumb"

DEMO=$(mktemp -d "${TMPDIR:-/tmp}/breadcrumb-demo.XXXXXX")
export BREADCRUMB_HOME="$DEMO/home"
# Own port, so the demo never clashes with a real `breadcrumb serve`.
export BREADCRUMB_PORT="${BREADCRUMB_PORT:-7714}"
REPO="$DEMO/shop"
mkdir -p "$REPO/src/payments" "$REPO/db"
cd "$REPO"
git init -q -b main
git -c user.name=demo -c user.email=demo@example.com commit -q --allow-empty -m "start"
echo 'fn charge() {}' > src/payments/charge.rs
echo '-- migration' > db/002_add_orders.sql
git init -q --bare "$DEMO/origin.git"
git remote add origin "$DEMO/origin.git"

"$BC" add --push "Remove the CORS allow-all I added for local testing" >/dev/null
"$BC" add --file 'src/payments/**' "Amounts are in cents, not dollars" >/dev/null
"$BC" add --file '*.sql' "Every migration needs a down step" >/dev/null
"$BC" add --branch 'release/*' "Bump the version and update CHANGELOG" >/dev/null
"$BC" add "Ask Sam about the rate limit before Friday" >/dev/null
"$BC" hook install >/dev/null

echo
"$BC" list
echo
echo "==> try the push gate (it should refuse):"
git push origin main 2>&1 | sed 's/^/    /' || true
echo
cat <<MSG
==> Demo repo:   $REPO
    Notes home:  $BREADCRUMB_HOME

    In another terminal, try:
      export BREADCRUMB_HOME="$BREADCRUMB_HOME"
      cd "$REPO"
      $BC list --file src/payments/charge.rs   # the payments note fires
      $BC done 1 && git push origin main       # gate opens
      git checkout -b release/1.0 && $BC list  # release note appears

==> Starting the board (Ctrl-C to stop)...
MSG
exec "$BC" serve --open
