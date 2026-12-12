cmake_minimum_required(VERSION 3.20)
project(win_hwenc LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)

add_library(win_hwenc STATIC
    src/hwenc.cpp
)

target_include_directories(win_hwenc PUBLIC
    ${CMAKE_CURRENT_SOURCE_DIR}/include
)
target_include_directories(win_hwenc PRIVATE vendor/amf)
target_link_libraries(win_hwenc PUBLIC d3d11 dxgi)
