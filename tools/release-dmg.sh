#!/bin/bash
# X — 서명, 공증, DMG 만들기 (직접 배포용)
#
# 자격 증명은 환경 변수에서, 없으면 ~/.zshrc의 같은 이름 변수에서 읽는다. 값은 출력하지 않는다.
#   APP_STORE_CONNECT_API_KEY_ID, APP_STORE_CONNECT_ISSUER_ID, APP_STORE_CONNECT_KEY_PATH(.p8 경로)
#
# 결과물: dist/X-<버전>.dmg (앱과 DMG 모두 공증하고 티켓을 붙인다)
set -euo pipefail
cd "$(dirname "$0")/.."

zshrc_var() {
  [ -f ~/.zshrc ] || return 0
  sed -nE "s/^(export[[:space:]]+)?$1=['\"]?([^'\"]*)['\"]?[[:space:]]*$/\2/p" ~/.zshrc | tail -1
}
for v in APP_STORE_CONNECT_API_KEY_ID APP_STORE_CONNECT_ISSUER_ID APP_STORE_CONNECT_KEY_PATH; do
  [ -n "${!v:-}" ] || export "$v=$(zshrc_var "$v")"
  [ -n "${!v}" ] || { echo "오류: $v 를 찾을 수 없다"; exit 1; }
done
export APP_STORE_CONNECT_KEY_PATH="${APP_STORE_CONNECT_KEY_PATH/#\~/$HOME}"
[ -f "$APP_STORE_CONNECT_KEY_PATH" ] || { echo "오류: API 키 파일이 없다"; exit 1; }
NOTARY=(--key "$APP_STORE_CONNECT_KEY_PATH" --key-id "$APP_STORE_CONNECT_API_KEY_ID" --issuer "$APP_STORE_CONNECT_ISSUER_ID")

VERSION=$(sed -nE 's/^version = "([0-9.]+)"/\1/p' Cargo.toml | head -1)
DMG="dist/X-${VERSION}.dmg"
WORK=$(mktemp -d "${TMPDIR:-/tmp}/x-release.XXXXXX")
trap 'hdiutil detach "$WORK/mnt" -quiet 2>/dev/null || true; rm -rf "$WORK"' EXIT

echo "==> 빌드, 서명, 앱 공증"
cargo xtask dist

echo "==> DMG"
mkdir -p "$WORK/stage" "$WORK/mnt"
ditto dist/X.app "$WORK/stage/X.app"
cp LICENSE "$WORK/stage/LICENSE.txt"
ln -s /Applications "$WORK/stage/Applications"
rm -f "$DMG"
hdiutil create -volname "X ${VERSION}" -srcfolder "$WORK/stage" -ov -format UDZO "$DMG" -quiet
IDENTITY=$(security find-identity -v -p codesigning | awk '/Developer ID Application/{print $2; exit}')
codesign -s "$IDENTITY" --timestamp "$DMG"

echo "==> DMG 공증"
xcrun notarytool submit "$DMG" "${NOTARY[@]}" --wait | tee "$WORK/notary.log" | grep -E "status:" || true
grep -q "status: Accepted" "$WORK/notary.log" || { echo "오류: DMG 공증 실패"; exit 1; }
xcrun stapler staple -q "$DMG"

echo "==> 확인"
xcrun stapler validate -q "$DMG"
hdiutil attach "$DMG" -nobrowse -readonly -mountpoint "$WORK/mnt" -quiet
spctl -a -t exec -vv "$WORK/mnt/X.app"
hdiutil detach "$WORK/mnt" -quiet
shasum -a 256 "$DMG"
