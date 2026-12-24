# A static musl binary in an image that holds nothing else.
# Run with --network host: see README.md.
FROM rust:1.96-alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
RUN cargo build --release --locked

FROM scratch
COPY --from=build /src/target/release/punktfunk-invite-server /punktfunk-invite-server
COPY LICENSE-MIT LICENSE-APACHE /
USER 65534:65534
ENTRYPOINT ["/punktfunk-invite-server"]
