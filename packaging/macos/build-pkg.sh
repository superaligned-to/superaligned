#!/bin/sh
set -eu

if [ "$#" -ne 4 ]; then
  echo "usage: build-pkg.sh <version> <arch> <stage_dir> <out_pkg>" >&2
  exit 1
fi

version="$1"
arch="$2"
stage_dir="$3"
out_pkg="$4"

case "$arch" in
  arm64|x86_64) ;;
  *)
    echo "unsupported macOS pkg arch: $arch" >&2
    exit 1
    ;;
esac

resources="$(cd "$(dirname "$0")" && pwd)/resources"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

mkdir -p "$work/root/usr/local/bin"
for bin in superaligned aclp-hook superaligned-worker; do
  cp "$stage_dir/$bin" "$work/root/usr/local/bin/$bin"
  chmod 0755 "$work/root/usr/local/bin/$bin"
done

pkgbuild \
  --root "$work/root" \
  --identifier "to.superaligned.cli" \
  --version "$version" \
  --install-location "/" \
  "$work/superaligned-cli.pkg"

cat > "$work/distribution.xml" <<EOF
<?xml version="1.0" encoding="utf-8"?>
<installer-gui-script minSpecVersion="2">
  <title>Superaligned ${version}</title>
  <organization>to.superaligned</organization>
  <background file="background.png" mime-type="image/png" alignment="bottomleft" scaling="none"/>
  <background-darkAqua file="background.png" mime-type="image/png" alignment="bottomleft" scaling="none"/>
  <domains enable_localSystem="true" />
  <options customize="never" require-scripts="false" hostArchitectures="${arch}" />
  <choices-outline>
    <line choice="default">
      <line choice="to.superaligned.cli"/>
    </line>
  </choices-outline>
  <choice id="default"/>
  <choice id="to.superaligned.cli" visible="false">
    <pkg-ref id="to.superaligned.cli"/>
  </choice>
  <pkg-ref id="to.superaligned.cli" version="${version}" onConclusion="none">superaligned-cli.pkg</pkg-ref>
</installer-gui-script>
EOF

mkdir -p "$(dirname "$out_pkg")"
if [ -n "${APPLE_INSTALLER_SIGNING_IDENTITY:-}" ]; then
  productbuild \
    --distribution "$work/distribution.xml" \
    --package-path "$work" \
    --resources "$resources" \
    --sign "$APPLE_INSTALLER_SIGNING_IDENTITY" \
    "$out_pkg"
else
  productbuild \
    --distribution "$work/distribution.xml" \
    --package-path "$work" \
    --resources "$resources" \
    "$out_pkg"
fi

xar -tf "$out_pkg" >/dev/null
