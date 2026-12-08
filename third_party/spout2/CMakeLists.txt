cmake_minimum_required(VERSION 3.20)

# Local wrapper for the vendored Spout2 DirectX subset. This is not an upstream
# Spout2 CMakeLists; see README.md for the pinned files.
project(spout2_vendor LANGUAGES CXX)

if(NOT WIN32)
  message(FATAL_ERROR "The vendored Spout2 DirectX subset requires Windows")
endif()

add_library(spout2 STATIC
  SPOUTSDK/SpoutDirectX/SpoutDX/SpoutDX.cpp
  SPOUTSDK/SpoutGL/SpoutSharedMemory.cpp
  SPOUTSDK/SpoutGL/SpoutSenderNames.cpp
  SPOUTSDK/SpoutGL/SpoutDirectX.cpp
  SPOUTSDK/SpoutGL/SpoutFrameCount.cpp
  SPOUTSDK/SpoutGL/SpoutCopy.cpp
  SPOUTSDK/SpoutGL/SpoutUtils.cpp
)

target_include_directories(spout2
  PUBLIC
    "${CMAKE_CURRENT_SOURCE_DIR}/SPOUTSDK/SpoutDirectX/SpoutDX"
    "${CMAKE_CURRENT_SOURCE_DIR}/SPOUTSDK/SpoutGL"
)

target_compile_features(spout2 PUBLIC cxx_std_17)

target_link_libraries(spout2
  PUBLIC
    d3d11
    dxgi
    d3d9
    shlwapi
    shell32
    advapi32
    version
    ole32
    oleaut32
    uuid
)
