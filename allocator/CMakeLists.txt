cmake_minimum_required(VERSION 3.20)
project(atlas_alloc C)

set(CMAKE_C_STANDARD 17)
set(CMAKE_C_STANDARD_REQUIRED ON)

add_library(atlas_alloc_obj OBJECT src/atlas_alloc.c)
target_include_directories(atlas_alloc_obj PUBLIC ${CMAKE_CURRENT_SOURCE_DIR}/include)
target_compile_options(atlas_alloc_obj PRIVATE -Wall -Wextra -Werror -O2 -fPIC)

add_library(atlas_alloc STATIC $<TARGET_OBJECTS:atlas_alloc_obj>)
add_library(atlas_alloc_shared SHARED $<TARGET_OBJECTS:atlas_alloc_obj>)
target_include_directories(atlas_alloc PUBLIC ${CMAKE_CURRENT_SOURCE_DIR}/include)
target_include_directories(atlas_alloc_shared PUBLIC ${CMAKE_CURRENT_SOURCE_DIR}/include)

add_executable(test_allocator tests/test_allocator.c)
target_link_libraries(test_allocator PRIVATE atlas_alloc)
target_compile_options(test_allocator PRIVATE -Wall -Wextra -Werror -O2)

add_executable(test_allocator_san tests/test_allocator.c src/atlas_alloc.c)
target_include_directories(test_allocator_san PRIVATE ${CMAKE_CURRENT_SOURCE_DIR}/include)
target_compile_options(test_allocator_san PRIVATE -Wall -Wextra -Werror -O1 -g -fsanitize=address,undefined -fno-omit-frame-pointer)
target_link_options(test_allocator_san PRIVATE -fsanitize=address,undefined)

enable_testing()
add_test(NAME allocator_unit COMMAND test_allocator)
