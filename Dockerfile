# Copies in the static binaries the release workflow built; for a build from
# source, run cargo for the musl target and put the result in dist/<arch>/.
FROM scratch
ARG TARGETARCH
COPY dist/${TARGETARCH}/bambu-discovery-relay /bambu-discovery-relay
COPY LICENSE /LICENSE
USER 65534:65534
ENTRYPOINT ["/bambu-discovery-relay"]
