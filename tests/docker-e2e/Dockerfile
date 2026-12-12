FROM ubuntu:24.04

RUN apt-get update && \
    apt-get install -y --no-install-recommends git ca-certificates && \
    rm -rf /var/lib/apt/lists/* && \
    useradd -m -s /bin/bash devuser

USER devuser
WORKDIR /home/devuser

RUN mkdir -p /home/devuser/workspace-rw /home/devuser/workspace-ro && \
    echo "hello from ubuntu container" > /home/devuser/workspace-rw/hello.txt && \
    echo "immutable reference doc" > /home/devuser/workspace-ro/spec.md && \
    cd /home/devuser/workspace-rw && \
    git init -q -b main && \
    git config user.email "devuser@ubuntu-e2e.local" && \
    git config user.name "Dev User" && \
    git add hello.txt && \
    git commit -q -m "initial commit"

EXPOSE 48721

CMD ["sh", "-c", "agentbridge-companion init && agentbridge-companion workspaces add demo /home/devuser/workspace-rw && agentbridge-companion workspaces add readonly-docs /home/devuser/workspace-ro --read-only && exec agentbridge-companion serve --bind 0.0.0.0 --allow-insecure-bind --port 48721"]
