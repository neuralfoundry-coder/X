#!/bin/bash
# X — 서명, 공증, DMG 만들기 (직접 배포용)
#
# 공증 자격 증명은 키체인에 저장한 프로필을 쓴다. 저장소나 환경 변수에 적지 않는다.
#   xcrun notarytool store-credentials x-notary      (한 번만)
# 다른 이름이면 X_NOTARY_PROFILE로 정한다.
#
# 결과물: dist/X-<버전>.dmg (앱과 DMG 모두 공증하고 티켓을 붙인다)
set -euo pipefail
cd "$(dirname "$0")/.."

export X_NOTARY_PROFILE="${X_NOTARY_PROFILE:-x-notary}"
NOTARY=(--keychain-profile "$X_NOTARY_PROFILE")
xcrun notarytool history "${NOTARY[@]}" >/dev/null 2>&1 || { echo "오류: 공증 프로필 $X_NOTARY_PROFILE 을 쓸 수 없다"; exit 1; }

VERSION=$(sed -nE 's/^version = "([0-9.]+)"/\1/p' Cargo.toml | head -1)
DMG="dist/X-${VERSION}.dmg"
WORK=$(mktemp -d "${TMPDIR:-/tmp}/x-release.XXXXXX")
trap 'hdiutil detach "$WORK/mnt" -quiet 2>/dev/null || true; rm -rf "$WORK"' EXIT

echo "==> 빌드, 서명, 앱 공증"
cargo xtask dist

# 실행 파일에 빌드한 사람의 이름이나 집 폴더 경로가 남으면 배포하지 않는다.
if find dist/X.app -type f -print0 | xargs -0 strings - 2>/dev/null | grep -qiF "$(id -un)"; then
  echo "오류: 앱 안에 사용자 이름이 남아 있다"; exit 1
fi

echo "==> DMG"
mkdir -p "$WORK/stage" "$WORK/mnt"
ditto dist/X.app "$WORK/stage/X.app"
cp LICENSE "$WORK/stage/LICENSE.txt"
cp TERMS.md "$WORK/stage/TERMS.txt"
cp TERMS.ko.md "$WORK/stage/이용약관.txt"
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
