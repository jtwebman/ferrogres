# Linux build/check environment for ferrogres (P9-10a). Used by scripts/linux-check.sh.
FROM ubuntu:26.04
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential bison flex meson ninja-build pkg-config python3 perl libipc-run-perl \
    libssl-dev tzdata libxml2-dev libxslt1-dev libldap-dev libpam0g-dev libreadline-dev zlib1g-dev liblz4-dev libzstd-dev \
    git curl ca-certificates rsync procps locales psmisc iproute2 \
 && printf '%s\n' 'en_US.UTF-8 UTF-8' 'de_DE.UTF-8 UTF-8' 'sv_SE.UTF-8 UTF-8' 'fr_FR.UTF-8 UTF-8' \
    'en_US ISO-8859-1' 'en_US.ISO-8859-15 ISO-8859-15' 'cs_CZ ISO-8859-2' > /etc/locale.gen && locale-gen \
 && rm -rf /var/lib/apt/lists/*
# (26.04 for OpenSSL >= 3.5: the post-quantum TLS tests need it in libpq.)
# The stock build needs the same Unicode version as ours (ICU 79 = Unicode 18, as on the Mac); distros ship older.
RUN curl -sSL https://github.com/unicode-org/icu/releases/download/release-79.1/icu4c-79.1-sources.tgz | tar xz -C /tmp \
 && cd /tmp/icu/source && ./configure --prefix=/opt/icu79 -q && make -j"$(nproc)" >/dev/null && make install >/dev/null \
 && rm -rf /tmp/icu
ENV PKG_CONFIG_PATH=/opt/icu79/lib/pkgconfig LD_LIBRARY_PATH=/opt/icu79/lib LANG=en_US.UTF-8
# perf for scripts/linux-profile.sh (linux-perf = the kernel-independent perf binary; needs --cap-add SYS_ADMIN/PERFMON at run time).
RUN apt-get update && apt-get install -y --no-install-recommends linux-perf && rm -rf /var/lib/apt/lists/*
# jemalloc and mimalloc for LD_PRELOAD allocator measurements (FERRO_ALLOC in scripts/ferro-server.sh).
RUN apt-get update && apt-get install -y --no-install-recommends libjemalloc2 libmimalloc3 && rm -rf /var/lib/apt/lists/*
# Postgres refuses to run as root.
RUN userdel -r ubuntu 2>/dev/null; useradd -m -u 1000 -s /bin/bash dev && mkdir /work && chown dev /work
USER dev
ENV PATH=/home/dev/.cargo/bin:$PATH
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --default-toolchain 1.99.1 --profile minimal -c clippy -c rustfmt
WORKDIR /work/ferrogres
# strace for per-statement syscall counts (P5-69; the VM has no tracefs, so perf trace is out). Needs --cap-add SYS_PTRACE.
USER root
RUN apt-get update && apt-get install -y --no-install-recommends strace && rm -rf /var/lib/apt/lists/*
USER dev
