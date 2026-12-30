cmake_minimum_required(VERSION 3.20)
project(atlas_opt CXX)

set(CMAKE_CXX_STANDARD 23)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

add_library(atlas_opt_obj OBJECT src/atlas_opt.cpp)
target_include_directories(atlas_opt_obj PUBLIC ${CMAKE_CURRENT_SOURCE_DIR}/include)
target_compile_options(atlas_opt_obj PRIVATE -Wall -Wextra -Wno-unused-parameter -O2 -fPIC)

add_library(atlas_opt STATIC $<TARGET_OBJECTS:atlas_opt_obj>)
add_library(atlas_opt_shared SHARED $<TARGET_OBJECTS:atlas_opt_obj>)
target_include_directories(atlas_opt PUBLIC ${CMAKE_CURRENT_SOURCE_DIR}/include)
target_include_directories(atlas_opt_shared PUBLIC ${CMAKE_CURRENT_SOURCE_DIR}/include)

add_executable(test_optimizer tests/test_optimizer.cpp)
target_link_libraries(test_optimizer PRIVATE atlas_opt)
target_compile_options(test_optimizer PRIVATE -Wall -Wextra -O2)
