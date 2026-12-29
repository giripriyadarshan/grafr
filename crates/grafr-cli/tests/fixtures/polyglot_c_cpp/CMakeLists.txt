cmake_minimum_required(VERSION 3.20)
project(billing_cpp LANGUAGES C CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)

find_package(OpenSSL REQUIRED)
find_package(SQLite3 REQUIRED)
find_package(GTest REQUIRED)

add_library(billing_core
  src/stripe_gateway.cpp
  src/ledger.cpp
  src/http_api.cpp
  src/ffi.c
)

target_include_directories(billing_core PUBLIC
  $<BUILD_INTERFACE:${CMAKE_CURRENT_SOURCE_DIR}/include>
  $<INSTALL_INTERFACE:include>
)

target_link_libraries(billing_core PRIVATE OpenSSL::SSL SQLite::SQLite3)

add_executable(billing_tests
  tests/ledger_test.cpp
)
target_link_libraries(billing_tests PRIVATE billing_core GTest::gtest_main)
