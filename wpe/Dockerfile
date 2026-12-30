# Ubuntu 22.04 with what wpe/build.sh needs; clang 18 from LLVM's repository (as CI uses).
#   docker build -t lintel-wpe wpe
#   docker run --rm -v <work>:/work -v $PWD/wpe:/wpe:ro \
#     --user $(id -u):$(id -g) lintel-wpe /wpe/build.sh /work
FROM ubuntu:22.04
ENV DEBIAN_FRONTEND=noninteractive
COPY build.sh /tmp/build.sh
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl gnupg \
 && curl -fsSL https://apt.llvm.org/llvm-snapshot.gpg.key | gpg --dearmor -o /usr/share/keyrings/llvm.gpg \
 && echo 'deb [signed-by=/usr/share/keyrings/llvm.gpg] http://apt.llvm.org/jammy/ llvm-toolchain-jammy-18 main' \
   > /etc/apt/sources.list.d/llvm.list \
 && apt-get update && apt-get install -y --no-install-recommends $(bash /tmp/build.sh --apt) \
 && rm -rf /var/lib/apt/lists/* /tmp/build.sh
