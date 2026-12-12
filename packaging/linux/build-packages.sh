#!/bin/sh
set -eu

if [ "$#" -ne 4 ]; then
  echo "usage: build-packages.sh <version> <target_name> <stage_dir> <out_dir>" >&2
  exit 1
fi

version="$1"
target_name="$2"
stage_dir="$3"
out_dir="$4"

case "$target_name" in
  linux-x86_64)
    deb_arch="amd64"
    rpm_arch="x86_64"
    ;;
  linux-aarch64)
    deb_arch="arm64"
    rpm_arch="aarch64"
    ;;
  *)
    echo "unsupported Linux target: $target_name" >&2
    exit 1
    ;;
esac

pkg_version="$(printf '%s' "$version" | tr '-' '~')"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

deb_root="$work/debroot"
mkdir -p "$deb_root/DEBIAN" "$deb_root/usr/bin"
for bin in superaligned aclp-hook superaligned-worker; do
  cp "$stage_dir/$bin" "$deb_root/usr/bin/$bin"
  chmod 0755 "$deb_root/usr/bin/$bin"
done

installed_kb="$(du -sk "$deb_root/usr" | cut -f1)"
cat > "$deb_root/DEBIAN/control" <<EOF
Package: superaligned
Version: ${pkg_version}
Section: devel
Priority: optional
Architecture: ${deb_arch}
Installed-Size: ${installed_kb}
Maintainer: Superaligned S.r.l. <support@superaligned.to>
Homepage: https://superaligned.to
Description: Multiplayer memory engine and CLI for humans and AI agents
 Superaligned ships the superaligned CLI, aclp-hook, and superaligned-worker
 static binaries backed by PostgreSQL.
EOF

mkdir -p "$out_dir"
out_deb="$out_dir/superaligned-${target_name}.deb"
dpkg-deb --root-owner-group --build "$deb_root" "$out_deb"
dpkg-deb --info "$out_deb" >/dev/null
dpkg-deb --contents "$out_deb" >/dev/null

rpm_top="$work/rpmbuild"
mkdir -p "$rpm_top/BUILD" "$rpm_top/RPMS" "$rpm_top/SOURCES" "$rpm_top/SPECS" "$rpm_top/SRPMS"
abs_stage="$(cd "$stage_dir" && pwd)"

cat > "$rpm_top/SPECS/superaligned.spec" <<EOF
%define _build_id_links none
%global debug_package %{nil}
%global _binary_payload w9.gzdio
%global __strip /bin/true

Name: superaligned
Version: ${pkg_version}
Release: 1
Summary: Multiplayer memory engine and CLI for humans and AI agents
License: MIT
URL: https://superaligned.to
BuildArch: ${rpm_arch}

%description
Superaligned ships the superaligned CLI, aclp-hook, and superaligned-worker
static binaries backed by PostgreSQL.

%install
install -d %{buildroot}/usr/bin
install -m 0755 "${abs_stage}/superaligned" %{buildroot}/usr/bin/superaligned
install -m 0755 "${abs_stage}/aclp-hook" %{buildroot}/usr/bin/aclp-hook
install -m 0755 "${abs_stage}/superaligned-worker" %{buildroot}/usr/bin/superaligned-worker

%files
/usr/bin/superaligned
/usr/bin/aclp-hook
/usr/bin/superaligned-worker
EOF

rpmbuild \
  --define "_topdir $rpm_top" \
  --target "$rpm_arch" \
  -bb "$rpm_top/SPECS/superaligned.spec"

built_rpm="$(find "$rpm_top/RPMS" -name '*.rpm' | head -n 1)"
if [ -z "$built_rpm" ]; then
  echo "rpmbuild produced no rpm" >&2
  exit 1
fi

out_rpm="$out_dir/superaligned-${target_name}.rpm"
cp "$built_rpm" "$out_rpm"
rpm -qpi "$out_rpm" >/dev/null
rpm -qpl "$out_rpm" >/dev/null
