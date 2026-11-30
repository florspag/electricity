#!/usr/bin/env sh
# Build the WebAssembly trading screen into gui/web/pkg and optionally serve it.
#   ./gui/build.sh          build
#   ./gui/build.sh serve    build, then serve on http://localhost:8080
set -e
cd "$(dirname "$0")"
wasm-pack build --target web --release --out-dir web/pkg --no-typescript
if [ "$1" = "serve" ]; then
  echo "Open http://localhost:8080"
  python3 -m http.server 8080 --directory web
fi
