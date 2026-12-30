SHELL := /bin/bash
ROOT := $(CURDIR)
BUILD_DIR := $(ROOT)/build
SAN_BUILD_DIR := $(ROOT)/build-sanitize
LIB_DIR := $(BUILD_DIR)/lib
CORE_DIR := $(ROOT)/core
POLICY_DIR := $(ROOT)/policy
POLICY_BIN := $(POLICY_DIR)/target/atlas_policy
ATLAS_BIN := $(CORE_DIR)/target/release/atlas
BLOOD_BIN := /root/.blood/bin/blood
JOBS := 12

export PATH := /root/.blood/bin:$(PATH)

.PHONY: all build test run benchmark sanitize verify api-test clean policy

all: build

build: $(LIB_DIR)/libatlas_alloc.a $(LIB_DIR)/libatlas_opt.a $(POLICY_BIN) $(ATLAS_BIN)

$(LIB_DIR)/libatlas_alloc.a $(LIB_DIR)/libatlas_opt.a: CMakeLists.txt bindings/atlas_alloc.h bindings/atlas_opt.h allocator/atlas_alloc.c optimizer/atlas_opt.cpp
	cmake -S $(ROOT) -B $(BUILD_DIR) -G Ninja -DCMAKE_BUILD_TYPE=Release
	cmake --build $(BUILD_DIR) -j $(JOBS)

$(POLICY_BIN): $(wildcard policy/*.blood) policy/package.blood policy/package.lock
	cd $(POLICY_DIR) && BLOOD_JOBS=$(JOBS) $(BLOOD_BIN) build main.blood -o target/atlas_policy

$(ATLAS_BIN): $(LIB_DIR)/libatlas_alloc.a $(LIB_DIR)/libatlas_opt.a $(wildcard core/src/*.rs) core/Cargo.toml core/build.rs
	ATLAS_LIB_DIR=$(LIB_DIR) CARGO_BUILD_JOBS=$(JOBS) cargo build --release --manifest-path $(CORE_DIR)/Cargo.toml

test: build
	$(BUILD_DIR)/bin/atlas_alloc_tests
	$(BUILD_DIR)/bin/atlas_opt_tests
	cd $(POLICY_DIR) && $(BLOOD_BIN) test
	ATLAS_LIB_DIR=$(LIB_DIR) ATLAS_POLICY_BIN=$(POLICY_BIN) cargo test --manifest-path $(CORE_DIR)/Cargo.toml

run: build
	$(ATLAS_BIN) serve --data-dir $(ROOT)/data --addr 127.0.0.1:9080

benchmark: build
	mkdir -p $(ROOT)/benchmarks/results
	$(ATLAS_BIN) benchmark --out $(ROOT)/benchmarks/results --seed 1 --repeats-a-c 3 --repeats-d-e 2

sanitize:
	cmake -S $(ROOT) -B $(SAN_BUILD_DIR) -G Ninja -DCMAKE_BUILD_TYPE=Debug -DATLAS_SANITIZE=ON
	cmake --build $(SAN_BUILD_DIR) -j $(JOBS)
	ASAN_OPTIONS=detect_leaks=1:halt_on_error=1 UBSAN_OPTIONS=halt_on_error=1:print_stacktrace=1 $(SAN_BUILD_DIR)/bin/atlas_alloc_tests
	ASAN_OPTIONS=detect_leaks=1:halt_on_error=1 UBSAN_OPTIONS=halt_on_error=1:print_stacktrace=1 $(SAN_BUILD_DIR)/bin/atlas_opt_tests
	cd $(POLICY_DIR) && $(BLOOD_BIN) test

api-test: build
	bash $(ROOT)/scripts/verify_api.sh

verify: build test sanitize api-test
	$(ATLAS_BIN) policy-ping --policy-bin $(POLICY_BIN)

clean:
	rm -rf $(BUILD_DIR) $(SAN_BUILD_DIR) $(ROOT)/data $(POLICY_DIR)/target $(CORE_DIR)/target
