#!/usr/bin/env bash
set -euo pipefail

project_dir="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
build_dir="$project_dir/target/rpm"
top_dir="$build_dir/rpmbuild"
source_dir="$top_dir/SOURCES"
package_root="$build_dir/package"
executable="$project_dir/target/release/hidemail"
rpm_libdir="$(rpm --eval '%{_libdir}')"
version="$(sed -n '/^\[package\]$/,/^\[/s/^version = "\([^"]*\)"/\1/p' "$project_dir/Cargo.toml" | head -n 1)"

if [[ -z "$version" ]]; then
  printf 'Could not read the package version from Cargo.toml.\n' >&2
  exit 1
fi
if [[ "$version" == *-* ]]; then
  rpm_version="${version%%-*}"
  rpm_release="0.${version#*-}"
else
  rpm_version="$version"
  rpm_release="1"
fi

build_args=(--locked --bin hidemail --manifest-path "$project_dir/Cargo.toml" --release --no-default-features --features remote-content,gpu-renderer)
if [[ "${HIDEMAIL_SKIP_BUILD:-0}" == "1" ]]; then
  if [[ ! -x "$executable" ]]; then
    printf 'HIDEMAIL_SKIP_BUILD=1 requires an existing release executable.\n' >&2
    exit 1
  fi
else
  cargo build "${build_args[@]}"
fi
architecture="$(python3 "$project_dir/scripts/linux-elf.py" arch "$executable")"
read -r machine _ pdfium_target <<<"$architecture"

rm -rf "$build_dir"
mkdir -p "$source_dir" "$top_dir/BUILD" "$top_dir/BUILDROOT" "$top_dir/RPMS" "$top_dir/SPECS" "$top_dir/SRPMS"
install -Dm0755 "$executable" "$package_root/usr/bin/hidemail"
python3 "$project_dir/scripts/stage-pdfium.py" "$pdfium_target" "$package_root$rpm_libdir/hidemail"
python3 "$project_dir/scripts/test-pdf-preview.py" "$package_root/usr/bin/hidemail"
python3 "$project_dir/scripts/linux-elf.py" verify "$package_root"
install -m0755 "$package_root/usr/bin/hidemail" "$source_dir/hidemail"
install -m0755 "$package_root$rpm_libdir/hidemail/libpdfium.so" "$source_dir/libpdfium.so"
tar -C "$package_root$rpm_libdir/hidemail/pdfium-licenses" -czf "$source_dir/pdfium-licenses.tar.gz" .

python3 "$project_dir/scripts/stage-linux-metadata.py" --arch "$machine" "$build_dir/metadata" >/dev/null
install -m0644 "$build_dir/metadata/usr/share/applications/com.hachitech.hidemail.desktop" "$source_dir/com.hachitech.hidemail.desktop"
install -m0644 "$build_dir/metadata/usr/share/metainfo/com.hachitech.hidemail.metainfo.xml" "$source_dir/com.hachitech.hidemail.metainfo.xml"
install -m0644 "$project_dir/resources/app-icon/hidemail-masked-512.png" "$source_dir/com.hachitech.hidemail.png"
install -m0644 "$project_dir/resources/app-icon/hidemail-masked.svg" "$source_dir/com.hachitech.hidemail.svg"
install -m0644 "$project_dir/LICENSE" "$source_dir/LICENSE"
tar -C "$project_dir/LICENSES" -czf "$source_dir/LICENSES.tar.gz" .
install -m0644 "$project_dir/THIRD_PARTY_NOTICES.md" "$source_dir/THIRD_PARTY_NOTICES.md"
install -m0644 "$project_dir/resources/fonts/google-sans-flex/OFL.txt" "$source_dir/google-sans-flex-OFL.txt"
install -m0644 "$project_dir/resources/fonts/google-sans-flex/README.md" "$source_dir/google-sans-flex-README.md"

changelog_date="$(LC_ALL=C date --utc --date="@${SOURCE_DATE_EPOCH:-$(date +%s)}" '+%a %b %d %Y')"
sed \
  -e "s/@RPM_VERSION@/$rpm_version/g" \
  -e "s/@RPM_RELEASE@/$rpm_release/g" \
  -e "s/@RPM_CHANGELOG_DATE@/$changelog_date/g" \
  "$project_dir/resources/rpm/hidemail.spec.in" > "$top_dir/SPECS/hidemail.spec"

# Label the package with the executable's architecture, not the build machine's.
rpmbuild -bb \
  --target "$machine" \
  --define "_topdir $top_dir" \
  "$top_dir/SPECS/hidemail.spec"

mapfile -t packages < <(find "$top_dir/RPMS" -type f -name '*.rpm' -print)
if [[ "${#packages[@]}" != 1 ]]; then
  printf 'Expected one RPM, found %s.\n' "${#packages[@]}" >&2
  exit 1
fi
output="$build_dir/hidemail.rpm"
cp "${packages[0]}" "$output"
rpm -K "$output"
rpm -qpl "$output" >/dev/null
printf 'Built %s\n' "$output"
