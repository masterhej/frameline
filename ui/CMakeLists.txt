cmake_minimum_required(VERSION 3.24)
project(FramelineUI LANGUAGES CXX)

set(NUSKI_DIR "${CMAKE_CURRENT_SOURCE_DIR}/../../../devtech/nuski" CACHE PATH "Nuski source checkout")
if(NOT EXISTS "${NUSKI_DIR}/include/nuski/app/application.h")
    message(FATAL_ERROR "Nuski checkout missing. Set NUSKI_DIR to the Nuski source directory.")
endif()
set(NUSKI_BUILD_TESTS OFF)
set(NUSKI_BUILD_GALLERY OFF)
add_subdirectory("${NUSKI_DIR}" nuski EXCLUDE_FROM_ALL)

if(NOT CMAKE_RUNTIME_OUTPUT_DIRECTORY)
    set(CMAKE_RUNTIME_OUTPUT_DIRECTORY "${CMAKE_CURRENT_BINARY_DIR}")
endif()
configure_file(../packaging/frameline-service.sh "${CMAKE_RUNTIME_OUTPUT_DIRECTORY}/frameline-service" COPYONLY)

add_library(frameline_panel STATIC panel.cpp camera.cpp)
target_compile_features(frameline_panel PUBLIC cxx_std_20)
target_compile_options(frameline_panel PUBLIC -Wall -Wextra -Wpedantic)
target_link_libraries(frameline_panel PUBLIC Nuski::app)

add_executable(frameline-ui main.cpp)
target_link_libraries(frameline-ui PRIVATE frameline_panel)

enable_testing()
add_executable(frameline-ui-test EXCLUDE_FROM_ALL test.cpp)
target_link_libraries(frameline-ui-test PRIVATE frameline_panel Nuski::agent)
add_test(NAME panel COMMAND frameline-ui-test)
