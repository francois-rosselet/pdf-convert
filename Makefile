# Release flow: make test lint -> make publish -> projects deploy that ImageUri.
VERSION  ?= $(shell sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
ARCH     ?= arm64
REGION   ?= eu-central-2
ACCOUNT  ?= $(shell aws sts get-caller-identity --query Account --output text)
REPO     ?= pdf-convert
REGISTRY  = $(ACCOUNT).dkr.ecr.$(REGION).amazonaws.com
IMAGE     = $(REGISTRY)/$(REPO):$(VERSION)-$(ARCH)
PLATFORM  = $(if $(filter x86_64,$(ARCH)),linux/amd64,linux/arm64)

# deploy-time (per project)
STACK        ?= pdf-convert
INPUT_BUCKET ?=
PARAMS       ?=

.PHONY: test lint image repo publish deploy

test:
	cargo test --release --features lambda

lint:
	cargo clippy --release --features lambda --all-targets -- -D warnings
	cfn-lint template.yaml

image:
	docker buildx build --platform $(PLATFORM) --provenance=false \
	  --build-arg VERSION=$(VERSION) -t $(IMAGE) --load .

repo:  ## one-time: immutable tags so a version can never change under a project
	aws ecr describe-repositories --repository-names $(REPO) --region $(REGION) >/dev/null 2>&1 || \
	aws ecr create-repository --repository-name $(REPO) --region $(REGION) \
	  --image-tag-mutability IMMUTABLE --image-scanning-configuration scanOnPush=true

publish: repo image
	aws ecr get-login-password --region $(REGION) | docker login --username AWS --password-stdin $(REGISTRY)
	docker push $(IMAGE)
	@echo "Published $(IMAGE)"

deploy:
	@test -n "$(INPUT_BUCKET)" || (echo "INPUT_BUCKET is required" && exit 1)
	sam deploy --template-file template.yaml --stack-name $(STACK) --region $(REGION) \
	  --capabilities CAPABILITY_IAM --no-fail-on-empty-changeset \
	  --parameter-overrides ImageUri=$(IMAGE) Arch=$(ARCH) InputBucketName=$(INPUT_BUCKET) $(PARAMS)
