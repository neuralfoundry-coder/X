# X의 Linux 개발·시험 환경 (이미지 이름: x-linux-dev). 쓰는 법은 run.sh.
# X11(Xvfb + openbox), Wayland(sway 헤드리스), 모의 시스템 서비스(python-dbusmock)를 담는다.
FROM debian:trixie-slim

RUN apt-get update && apt-get install -y --no-install-recommends \
      build-essential pkg-config ca-certificates curl \
      libgtk-4-dev libgtk4-layer-shell-dev \
      xvfb openbox xdotool x11-xserver-utils sway \
      dbus python3-dbusmock \
      fonts-nanum adwaita-icon-theme-legacy librsvg2-common \
    && rm -rf /var/lib/apt/lists/* /usr/share/doc /usr/share/man

ENV RUSTUP_HOME=/opt/rustup PATH=/opt/rustbin/bin:$PATH
RUN curl -fsSL https://sh.rustup.rs | CARGO_HOME=/opt/rustbin sh -s -- -y --no-modify-path --profile minimal \
      --default-toolchain 1.99.1 -c clippy -c rustfmt \
    && useradd -m dev

# rust-toolchain.toml의 다른 OS 타깃까지 내려받지 않게 툴체인을 고정한다.
ENV CARGO_HOME=/cache/cargo CARGO_TARGET_DIR=/cache/target RUSTUP_TOOLCHAIN=1.99.1 LANG=C.UTF-8

# 글자 인식과 바코드 (있을 때만 쓰는 외부 도구).
RUN apt-get update && apt-get install -y --no-install-recommends tesseract-ocr tesseract-ocr-kor zbar-tools \
    && rm -rf /var/lib/apt/lists/* /usr/share/doc /usr/share/man
# 네트워크 요청(ureq의 native-tls)이 시스템 OpenSSL을 쓴다.
RUN apt-get update && apt-get install -y --no-install-recommends libssl-dev && rm -rf /var/lib/apt/lists/*
# 녹화 (있을 때만 쓰는 외부 도구). x264가 든 plugins-ugly는 넣지 않는다.
RUN apt-get update && apt-get install -y --no-install-recommends \
      gstreamer1.0-tools gstreamer1.0-plugins-base-apps gstreamer1.0-plugins-good gstreamer1.0-plugins-bad \
      gstreamer1.0-pipewire wireplumber gstreamer1.0-x gstreamer1.0-pulseaudio \
    && rm -rf /var/lib/apt/lists/* /usr/share/doc /usr/share/man
USER dev
WORKDIR /src
