# Builds only the exporter; the GPUI editor (gui/) is a desktop app and is not part of the image.
FROM docker.io/library/rust:1-alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY config ./config
COPY exporter ./exporter
RUN cargo build --release --locked -p minecraft-exporter

FROM scratch
COPY --from=build /src/target/release/minecraft-exporter /minecraft-exporter
USER 65534
EXPOSE 9150
ENTRYPOINT ["/minecraft-exporter"]
