cmake_minimum_required(VERSION 3.16)
project(rapidon_cpp VERSION 0.1.0 LANGUAGES C CXX)

# RAPIDON C++20 wrapper over librapidon (the C ABI in
# ../crates/rapidon-ffi). The wrapper itself is header-only
# (include/rapidon/rapidon.hpp); this file wires up the imported
# librapidon library, an example, a C++ test and a pure-C smoke test.
#
# By default (RAPIDON_BUILD_RUST=ON) CMake runs `cargo build --release`
# in ../crates/rapidon-ffi itself, so one cmake configure+build does
# everything. Set it OFF to link a prebuilt librapidon instead, and
# point RAPIDON_FFI_TARGET_DIR at the directory holding it.

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)
set(CMAKE_C_STANDARD 11)
set(CMAKE_C_STANDARD_REQUIRED ON)

if(NOT CMAKE_BUILD_TYPE)
  set(CMAKE_BUILD_TYPE Release)
endif()

option(RAPIDON_BUILD_RUST "Build librapidon with cargo as part of this build" ON)
option(RAPIDON_LINK_STATIC "Link the static librapidon instead of the shared one" OFF)
option(RAPIDON_BUILD_EXAMPLES "Build the C++ example" ON)
option(RAPIDON_BUILD_TESTS "Build the C++ test and the C smoke test" ON)

set(RAPIDON_FFI_DIR "${CMAKE_CURRENT_SOURCE_DIR}/../crates/rapidon-ffi"
    CACHE PATH "Directory of the rapidon-ffi crate")
set(RAPIDON_FFI_TARGET_DIR "${CMAKE_CURRENT_SOURCE_DIR}/../target/release"
    CACHE PATH "Directory containing librapidon (.so/.dylib/.dll/.a); rapidon-ffi is a workspace member, so cargo outputs to the workspace root target/")

if(WIN32)
  set(_rapidon_shared "${RAPIDON_FFI_TARGET_DIR}/rapidon.dll")
  set(_rapidon_static "${RAPIDON_FFI_TARGET_DIR}/rapidon.lib")
elseif(APPLE)
  set(_rapidon_shared "${RAPIDON_FFI_TARGET_DIR}/librapidon.dylib")
  set(_rapidon_static "${RAPIDON_FFI_TARGET_DIR}/librapidon.a")
else()
  set(_rapidon_shared "${RAPIDON_FFI_TARGET_DIR}/librapidon.so")
  set(_rapidon_static "${RAPIDON_FFI_TARGET_DIR}/librapidon.a")
endif()

if(RAPIDON_LINK_STATIC)
  set(_rapidon_lib "${_rapidon_static}")
  set(_rapidon_kind STATIC)
else()
  set(_rapidon_lib "${_rapidon_shared}")
  set(_rapidon_kind SHARED)
endif()

if(RAPIDON_BUILD_RUST)
  find_program(RAPIDON_CARGO cargo
    HINTS "$ENV{HOME}/.cargo/bin" "$ENV{HOME}/workspace/tools/cargo/bin")
  if(NOT RAPIDON_CARGO)
    message(FATAL_ERROR
      "cargo not found. Install Rust, put cargo on PATH, or configure "
      "with -DRAPIDON_BUILD_RUST=OFF and a prebuilt librapidon in "
      "RAPIDON_FFI_TARGET_DIR=${RAPIDON_FFI_TARGET_DIR}")
  endif()
  # cargo produces both the shared and the static library in one run.
  add_custom_command(
    OUTPUT "${_rapidon_shared}" "${_rapidon_static}"
    COMMAND "${RAPIDON_CARGO}" build --release
            --manifest-path "${RAPIDON_FFI_DIR}/Cargo.toml"
    WORKING_DIRECTORY "${RAPIDON_FFI_DIR}"
    COMMENT "Building librapidon (cargo build --release)"
    VERBATIM)
  add_custom_target(rapidon_ffi_build
    DEPENDS "${_rapidon_shared}" "${_rapidon_static}")
elseif(NOT EXISTS "${_rapidon_lib}")
  message(FATAL_ERROR
    "librapidon not found at ${_rapidon_lib}. Build it first:\n"
    "  cargo build --release --manifest-path ${RAPIDON_FFI_DIR}/Cargo.toml\n"
    "or configure with -DRAPIDON_BUILD_RUST=ON.")
endif()

# Imported C library: rapidon::rapidon
add_library(rapidon ${_rapidon_kind} IMPORTED GLOBAL)
set_target_properties(rapidon PROPERTIES
  IMPORTED_LOCATION "${_rapidon_lib}"
  INTERFACE_INCLUDE_DIRECTORIES "${RAPIDON_FFI_DIR}/include")
if(WIN32 AND NOT RAPIDON_LINK_STATIC)
  set_target_properties(rapidon PROPERTIES
    IMPORTED_IMPLIB "${RAPIDON_FFI_TARGET_DIR}/rapidon.dll.lib")
  target_compile_definitions(rapidon INTERFACE RAPIDON_SHARED)
endif()
if(RAPIDON_BUILD_RUST)
  add_dependencies(rapidon rapidon_ffi_build)
endif()
# A Rust staticlib needs these system libraries on Linux.
# --gc-sections matters for size: without it the linker keeps whole
# archive objects (measured: 8.2 MiB stripped test binary vs 3.9 MiB
# with it, matching the shared library).
if(RAPIDON_LINK_STATIC AND UNIX AND NOT APPLE)
  target_link_libraries(rapidon INTERFACE pthread dl m)
  target_link_options(rapidon INTERFACE "LINKER:--gc-sections")
endif()
add_library(rapidon::rapidon ALIAS rapidon)

# Header-only C++20 wrapper: rapidon::cpp
add_library(rapidon_cpp INTERFACE)
target_include_directories(rapidon_cpp INTERFACE
  "${CMAKE_CURRENT_SOURCE_DIR}/include")
target_compile_features(rapidon_cpp INTERFACE cxx_std_20)
target_link_libraries(rapidon_cpp INTERFACE rapidon::rapidon)
add_library(rapidon::cpp ALIAS rapidon_cpp)

if(RAPIDON_BUILD_EXAMPLES)
  add_executable(rapidon_http_get examples/http_get.cpp)
  target_link_libraries(rapidon_http_get PRIVATE rapidon::cpp)
endif()

if(RAPIDON_BUILD_TESTS)
  enable_testing()
  add_executable(rapidon_cpp_test tests/rapidon_cpp_test.cpp)
  target_link_libraries(rapidon_cpp_test PRIVATE rapidon::cpp)

  add_executable(rapidon_c_smoke tests/c_smoke.c)
  target_link_libraries(rapidon_c_smoke PRIVATE rapidon::rapidon)

  # Tiny standalone HTTP test server (same endpoint shapes as
  # tests/testserver/server.py) so the tests need no Python at all.
  add_executable(rapidon_test_server tests/test_server.cpp)
  find_package(Threads REQUIRED)
  target_link_libraries(rapidon_test_server PRIVATE Threads::Threads)

  # Both tests take the base URL of tests/testserver/server.py.
  # Start it first (see README.md), or use tests/run_tests.sh which
  # starts the server, runs both tests and stops it again.
  set(RAPIDON_TEST_BASE_URL "http://127.0.0.1:8931"
      CACHE STRING "Base URL of the RAPIDON test server for ctest")
  add_test(NAME rapidon_cpp_test
           COMMAND rapidon_cpp_test "${RAPIDON_TEST_BASE_URL}")
  add_test(NAME rapidon_c_smoke
           COMMAND rapidon_c_smoke "${RAPIDON_TEST_BASE_URL}")
endif()

# --------------------------------------------------------------------
# Install rules: C++ development package (J21)
#   cmake --install <build> --prefix <prefix>
# Installs librapidon (shared + static), rapidon.h,
# rapidon/rapidon.hpp, a find_package(rapidon) config, and the
# example. Consumers need no Rust toolchain.
# --------------------------------------------------------------------
include(GNUInstallDirs)
include(CMakePackageConfigHelpers)

install(FILES "${_rapidon_shared}" "${_rapidon_static}"
        DESTINATION "${CMAKE_INSTALL_LIBDIR}")
install(FILES "${RAPIDON_FFI_DIR}/include/rapidon.h"
        DESTINATION "${CMAKE_INSTALL_INCLUDEDIR}")
install(FILES "${CMAKE_CURRENT_SOURCE_DIR}/include/rapidon/rapidon.hpp"
        DESTINATION "${CMAKE_INSTALL_INCLUDEDIR}/rapidon")
if(RAPIDON_BUILD_EXAMPLES)
  install(TARGETS rapidon_http_get
          RUNTIME DESTINATION "${CMAKE_INSTALL_BINDIR}")
endif()
configure_package_config_file(
  "${CMAKE_CURRENT_SOURCE_DIR}/cmake/rapidonConfig.cmake.in"
  "${CMAKE_CURRENT_BINARY_DIR}/rapidonConfig.cmake"
  INSTALL_DESTINATION "${CMAKE_INSTALL_LIBDIR}/cmake/rapidon")
write_basic_package_version_file(
  "${CMAKE_CURRENT_BINARY_DIR}/rapidonConfigVersion.cmake"
  VERSION "${PROJECT_VERSION}"
  COMPATIBILITY SameMajorVersion)
install(FILES "${CMAKE_CURRENT_BINARY_DIR}/rapidonConfig.cmake"
              "${CMAKE_CURRENT_BINARY_DIR}/rapidonConfigVersion.cmake"
        DESTINATION "${CMAKE_INSTALL_LIBDIR}/cmake/rapidon")
