# syntax=docker/dockerfile:1
# Published once per version, deployed by many projects:
#   make publish VERSION=1.0.0 ARCH=arm64

ARG PDFIUM_TAG=native-v7988
ARG ORT_VERSION=1.27.0

# ---------- 1. Build on the Lambda OS (glibc 2.34) ----------------------------
FROM public.ecr.aws/amazonlinux/amazonlinux:2023 AS build
RUN dnf install -y gcc gcc-c++ make cmake perl tar gzip unzip python3-pip && dnf clean all
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable
ENV PATH=/root/.cargo/bin:$PATH
WORKDIR /src

# Dependency layer (cached until Cargo.toml / Cargo.lock change)
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src/lambda && touch src/lib.rs && echo 'fn main(){}' > src/lambda/main.rs \
    && cargo build --release --features lambda --bin pdf-convert && rm -rf src
COPY src ./src
RUN touch src/lib.rs src/lambda/main.rs && cargo build --release --features lambda --bin pdf-convert

# ---------- 2. Native OCR runtime (pinned) + verified models ------------------
ARG TARGETARCH
ARG PDFIUM_TAG
ARG ORT_VERSION
RUN set -eux; \
    case "$TARGETARCH" in \
      arm64) PDFIUM_ARCH=arm64; ORT_PLAT=manylinux_2_28_aarch64 ;; \
      *)     PDFIUM_ARCH=x64;   ORT_PLAT=manylinux_2_28_x86_64 ;; \
    esac; \
    mkdir -p /out/lib /out/models; \
    curl -sSfL "https://github.com/firecrawl/pdfium-rs/releases/download/${PDFIUM_TAG}/firecrawl-pdfium-linux-${PDFIUM_ARCH}.tgz" | tar xz -C /tmp; \
    cp /tmp/lib/libpdfium.so /out/lib/; \
    pip3 download --no-deps --only-binary=:all: --python-version 3.12 \
      --platform "$ORT_PLAT" "onnxruntime==${ORT_VERSION}" -d /tmp/ort; \
    unzip -j /tmp/ort/onnxruntime-*.whl 'onnxruntime/capi/libonnxruntime.so*' -d /tmp/ort; \
    cp /tmp/ort/libonnxruntime.so.${ORT_VERSION} /out/lib/libonnxruntime.so
RUN /src/target/release/pdf-convert --fetch-models /out/models

# ---------- 3. Runtime --------------------------------------------------------
FROM public.ecr.aws/lambda/provided:al2023
ARG VERSION=dev
LABEL org.opencontainers.image.title="pdf-convert" org.opencontainers.image.version="${VERSION}"
RUN dnf install -y libstdc++ && dnf clean all
COPY --from=build /out/lib/ /opt/lib/
COPY --from=build /out/models/ /opt/models/
COPY --from=build /src/target/release/pdf-convert ${LAMBDA_RUNTIME_DIR}/bootstrap
ENV PDFIUM_LIB_PATH=/opt/lib/libpdfium.so \
    ORT_DYLIB_PATH=/opt/lib/libonnxruntime.so \
    OCR_MODEL_DIR=/opt/models \
    PDF_INSPECTOR_MODEL_CACHE=/tmp/pdf-inspector \
    PDF_CONVERT_HANDLER=convert
CMD ["bootstrap"]
