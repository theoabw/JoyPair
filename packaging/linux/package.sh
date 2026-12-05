#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/../.."
version=$(cargo metadata --locked --no-deps --format-version 1 |
    jq -er '.packages[] | select(.name == "joypair") | .version')
if [[ ${GITHUB_REF_TYPE:-} == tag && $GITHUB_REF_NAME != "v$version" ]]; then
    echo "Release tag $GITHUB_REF_NAME must match Cargo.toml version $version" >&2
    exit 1
fi

arch_image=archlinux:base-devel-20261129.0.632636
dist="$PWD/dist"
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT

payload="$stage/payload"
desktop=io.github.theoabw.JoyPair
install -Dm755 target/release/joypair "$payload/usr/bin/joypair"
install -Dm755 target/release/joypair-cli "$payload/usr/bin/joypair-cli"
install -Dm644 "packaging/linux/$desktop.desktop" "$payload/usr/share/applications/$desktop.desktop"
install -Dm644 resources/joypair.png "$payload/usr/share/icons/hicolor/512x512/apps/joypair.png"
install -Dm644 LICENSE "$payload/usr/share/licenses/joypair/LICENSE"
install -Dm644 NOTICE "$payload/usr/share/doc/joypair/NOTICE"
desktop-file-validate "$payload/usr/share/applications/$desktop.desktop"

deb_version=${version/-/\~}
mkdir -p "$dist" "$stage/deb/DEBIAN"
cp -a "$payload/." "$stage/deb/"
install -m644 LICENSE "$stage/deb/usr/share/doc/joypair/copyright"
cat > "$stage/deb/DEBIAN/control" <<EOF
Package: joypair
Version: $deb_version
Section: games
Priority: optional
Architecture: amd64
Maintainer: JoyPair maintainers <theoabw@users.noreply.github.com>
Depends: bluez, hicolor-icon-theme, kmod, libcap2-bin, libc6 (>= 2.39), libfontconfig1, libfreetype6, libgcc-s1, libvulkan1, libwayland-client0, libxcb1, libxcb-shape0, libxcb-xfixes0, libxkbcommon0, libxkbcommon-x11-0, pkexec, udev
Homepage: https://github.com/theoabw/JoyPair
Description: Pair and wake Nintendo Switch controllers
 JoyPair supports fast wake, Bluetooth pairing, and virtual gamepad output.
EOF
deb="joypair_${deb_version}_amd64.deb"
dpkg-deb --root-owner-group --build "$stage/deb" "$dist/$deb"

cp packaging/linux/PKGBUILD "$stage/"
docker run --rm --network none --user "$(id -u):$(id -g)" --workdir /package \
    --security-opt no-new-privileges --cap-drop ALL \
    -e HOME=/tmp -e "JOYPAIR_VERSION=$version" \
    -v "$stage:/package" "$arch_image" makepkg --nodeps --noconfirm
arch_package="joypair-${version//-/}-1-x86_64.pkg.tar.zst"
install -m644 "$stage/$arch_package" "$dist/$arch_package"

# Install with each distribution's resolver in clean containers.
# shellcheck disable=SC2016
smoke_test='
    test -x /usr/bin/joypair
    joypair-cli --help
    test -f /usr/share/applications/io.github.theoabw.JoyPair.desktop
    test -f /usr/share/icons/hicolor/512x512/apps/joypair.png
    for tool in pkexec btmgmt setcap; do command -v "$tool"; done
    libraries=$(ldd /usr/bin/joypair)
    if grep -Fq "not found" <<< "$libraries"; then
        printf "%s\n" "$libraries" >&2
        exit 1
    fi
'
docker run --rm -v "$dist:/packages:ro" ubuntu:24.04 bash -euc '
    apt-get update -qq
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "/packages/$1"
    bash -euc "$2"
' _ "$deb" "$smoke_test"
docker run --rm -v "$dist:/packages:ro" "$arch_image" bash -euc '
    pacman-key --init
    pacman -Syu --noconfirm
    pacman -U --noconfirm "/packages/$1"
    bash -euc "$2"
' _ "$arch_package" "$smoke_test"
