cmake_minimum_required(VERSION 3.18)
project(bench-nunchuk CXX C)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)

set(LIBNUNCHUK_DIR "" CACHE PATH "libnunchuk source tree, submodules included")
add_subdirectory(${LIBNUNCHUK_DIR} libnunchuk EXCLUDE_FROM_ALL)

add_executable(bench-nunchuk main.cpp)
target_link_libraries(bench-nunchuk PRIVATE nunchuk)
