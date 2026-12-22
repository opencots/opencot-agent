# SPDX-License-Identifier: MIT
FROM node:24-trixie-slim AS unpack
WORKDIR /packages
COPY SHA256SUMS opencot-agent-*-linux-*.tgz ./
RUN set -eu; arch="$(node -p process.arch)"; \
    case "$arch" in x64|arm64) ;; *) exit 1;; esac; \
    set -- opencot-agent-*-linux-"$arch".tgz; test "$#" -eq 1; \
    awk -v name="$1" '$2 == name { print $0 }' SHA256SUMS | sha256sum -c -; \
    mkdir /opt/agent; tar -xzf "$1" -C /opt/agent --strip-components=1; \
    cd /opt/agent; node scripts/check-pack.mjs; \
    ldd runtime/opencot-host-core > /tmp/linked; ! grep -q 'not found' /tmp/linked

FROM node:24-trixie-slim
COPY --from=unpack /opt/agent /opt/agent
RUN mkdir -m 0700 /data && chown node:node /data && ln -s /opt/agent/src/cli.mjs /usr/local/bin/opencot-agent
ENV OPENCOT_AGENT_HOME=/data
USER node
WORKDIR /home/node
HEALTHCHECK --interval=30s --timeout=10s --start-period=20s --retries=3 CMD ["opencot-agent","health","--json"]
ENTRYPOINT ["/bin/sh","/opt/agent/deploy/start.sh"]
