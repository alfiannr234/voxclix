cmake_minimum_required(VERSION 3.22)
project(VoxClixApo LANGUAGES CXX)

if(NOT WIN32 OR NOT MSVC)
    message(FATAL_ERROR "VoxClix APO requires Windows with MSVC and the Windows Driver Kit (WDK).")
endif()

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)

add_library(voxclix_apo SHARED
    voxclix_apo.cpp
)

target_link_libraries(voxclix_apo PRIVATE
    ole32
    uuid
    audiobaseprocessingobject
)

set_target_properties(voxclix_apo PROPERTIES
    OUTPUT_NAME "voxclix_apo"
)
