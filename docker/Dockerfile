# Linux build/check environment for ferrogres (P9-10a). Used by scripts/linux-check.sh.
FROM ubuntu:24.04
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential bison flex meson ninja-build pkg-config python3 perl libipc-run-perl \
    libicu-dev libssl-dev libreadline-dev zlib1g-dev liblz4-dev libzstd-dev \
    git curl ca-certificates rsync procps locales psmisc iproute2 \
 && sed -i 's/^# *\(en_US.UTF-8\)/\1/' /etc/locale.gen && locale-gen \
 && rm -rf /var/lib/apt/lists/*
# Postgres refuses to run as root.
RUN userdel -r ubuntu 2>/dev/null; useradd -m -u 1000 -s /bin/bash dev && mkdir /work && chown dev /work
USER dev
ENV PATH=/home/dev/.cargo/bin:$PATH
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --default-toolchain 1.99.1 --profile minimal -c clippy -c rustfmt
WORKDIR /work/ferrogres
