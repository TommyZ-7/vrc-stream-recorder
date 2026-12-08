cmake_minimum_required(VERSION 3.20)
project(spout2-test-sender LANGUAGES CXX)

if(NOT WIN32)
  message(FATAL_ERROR "spout2-test-sender requires Windows and Direct3D 11")
endif()

set(SPOUT2_ROOT "${CMAKE_CURRENT_SOURCE_DIR}/../../third_party/spout2")

add_subdirectory("${SPOUT2_ROOT}" "${CMAKE_CURRENT_BINARY_DIR}/spout2")

add_executable(spout2-test-sender main.cpp)

target_compile_features(spout2-test-sender PRIVATE cxx_std_17)

target_link_libraries(spout2-test-sender PRIVATE spout2)

target_compile_options(spout2-test-sender PRIVATE
  $<$<CXX_COMPILER_ID:MSVC>:/W4>
)
