#!/bin/sh
# Linux 시험 컨테이너에서 명령을 돌린다. 예: tools/linux/run.sh cargo test -p x-pal-linux
#
# - 이미지 하나(x-linux-dev)만 쓰고 컨테이너는 끝나면 지운다. 특권과 호스트 장치를 주지 않는다.
# - 컨테이너 안의 root가 필요한 시험(x-inputd의 setgid 배치)은 X_LINUX_USER=0으로 부른다.
# - 산출물과 cargo 캐시는 X_LINUX_CACHE(기본 /Volumes/Docker/volumes/x-linux)에 둔다.
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
cache=${X_LINUX_CACHE:-/Volumes/Docker/volumes/x-linux}
if [ ! -d "$cache" ]; then
    echo "캐시 폴더가 없다: $cache (볼륨이 마운트됐는지 확인)" >&2
    exit 1
fi
free=$(df -g "$cache" 2>/dev/null | awk 'NR==2{print $4}')
if [ "${free:-99}" -lt 8 ]; then
    echo "여유 공간이 ${free} GB다. 8 GB 아래에서는 돌리지 않는다." >&2
    exit 1
fi
if [ "${1:-}" = build-image ]; then
    exec docker build -t x-linux-dev - < "$root/tools/linux/Dockerfile"
fi
exec docker run --rm --init ${X_LINUX_USER:+--user "$X_LINUX_USER"} \
    -v "$root:/src" -v "$cache:/cache" \
    -e CARGO_INCREMENTAL=0 -e CARGO_PROFILE_DEV_DEBUG=0 -e CARGO_PROFILE_TEST_DEBUG=0 \
    -e CARGO_BUILD_JOBS="${X_LINUX_JOBS:-6}" \
    x-linux-dev "$@"
