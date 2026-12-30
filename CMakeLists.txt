cmake_minimum_required(VERSION 3.20)
project(atlas_engine C CXX)

set(CMAKE_C_STANDARD 17)
set(CMAKE_C_STANDARD_REQUIRED ON)
set(CMAKE_CXX_STANDARD 23)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

option(ATLAS_SANITIZE "Enable AddressSanitizer and UndefinedBehaviorSanitizer" OFF)

if(ATLAS_SANITIZE)
    add_compile_options(-fsanitize=address,undefined -fno-omit-frame-pointer -g -O1)
    add_link_options(-fsanitize=address,undefined)
else()
    add_compile_options(-O2 -g)
endif()

add_compile_options(-Wall -Wextra)

set(CMAKE_ARCHIVE_OUTPUT_DIRECTORY ${CMAKE_BINARY_DIR}/lib)
set(CMAKE_RUNTIME_OUTPUT_DIRECTORY ${CMAKE_BINARY_DIR}/bin)

add_library(atlas_alloc STATIC allocator/atlas_alloc.c)
target_include_directories(atlas_alloc PUBLIC ${CMAKE_SOURCE_DIR}/bindings)

add_library(atlas_opt STATIC optimizer/atlas_opt.cpp)
target_include_directories(atlas_opt PUBLIC ${CMAKE_SOURCE_DIR}/bindings)
target_link_libraries(atlas_opt PUBLIC pthread)

add_executable(atlas_alloc_tests allocator/atlas_alloc_tests.c)
target_link_libraries(atlas_alloc_tests PRIVATE atlas_alloc)

add_executable(atlas_opt_tests optimizer/atlas_opt_tests.cpp)
target_link_libraries(atlas_opt_tests PRIVATE atlas_opt)
