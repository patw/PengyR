cmake_minimum_required(VERSION 3.16)

# Read the version from the root Cargo.toml's [workspace.package] section
# instead of hardcoding it here, so pengy_core/pengy-cli/pengy-web and this
# GUI never drift apart — bump the version in one place (Cargo.toml).
file(STRINGS "${CMAKE_CURRENT_SOURCE_DIR}/../Cargo.toml" PENGY_CARGO_VERSION_LINE REGEX "^version = ")
string(REGEX REPLACE "^version = \"([^\"]+)\".*" "\\1" PENGY_VERSION_FULL "${PENGY_CARGO_VERSION_LINE}")
# CMake's project(VERSION) only accepts plain dotted-numeric versions (no
# semver pre-release/build suffixes like "-beta"), so strip any such suffix
# here; Cargo itself still sees the full string for pengy_core/cli/web.
string(REGEX MATCH "^[0-9]+\\.[0-9]+\\.[0-9]+" PENGY_VERSION_STRING "${PENGY_VERSION_FULL}")

project(Pengy VERSION ${PENGY_VERSION_STRING} LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_AUTOMOC ON)
set(CMAKE_AUTORCC ON)

# Generate version.h from template
configure_file(
    ${CMAKE_SOURCE_DIR}/version.h.in
    ${CMAKE_BINARY_DIR}/version.h
    @ONLY
)

# Platform detection
if(APPLE)
  set(PENGY_PLATFORM "macOS")
elseif(WIN32)
  set(PENGY_PLATFORM "Windows")
else()
  set(PENGY_PLATFORM "Linux")
endif()
message(STATUS "Platform: ${PENGY_PLATFORM}")

find_package(Qt6 REQUIRED COMPONENTS Core Widgets Network Svg)

# ── Find Rust library ─────────────────────────────────────────────

set(RUST_TARGET_DIR "${RUST_TARGET_DIR}" CACHE PATH "Directory containing libpengy_core")
if(NOT RUST_TARGET_DIR)
  if(APPLE)
    execute_process(COMMAND uname -m OUTPUT_VARIABLE HOST_ARCH OUTPUT_STRIP_TRAILING_WHITESPACE)
    set(RUST_TARGET_DIR "${CMAKE_SOURCE_DIR}/../target/${HOST_ARCH}-apple-darwin/release")
  elseif(WIN32)
    set(RUST_TARGET_DIR "${CMAKE_SOURCE_DIR}/../target/x86_64-pc-windows-msvc/release")
  else()
    set(RUST_TARGET_DIR "${CMAKE_SOURCE_DIR}/../target/release")
  endif()
endif()

set(PENGY_CORE_LIB "")
set(PENGY_RUST_STATIC OFF)

# Try static first (.a or .lib), then shared (.so or .dylib or .dll)
if(WIN32)
  if(EXISTS "${RUST_TARGET_DIR}/pengy_core.lib")
    set(PENGY_CORE_LIB "${RUST_TARGET_DIR}/pengy_core.lib")
    set(PENGY_RUST_STATIC ON)
  elseif(EXISTS "${RUST_TARGET_DIR}/pengy_core.dll.lib")
    set(PENGY_CORE_LIB "${RUST_TARGET_DIR}/pengy_core.dll.lib")
  endif()
elseif(APPLE)
  if(EXISTS "${RUST_TARGET_DIR}/libpengy_core.a")
    set(PENGY_CORE_LIB "${RUST_TARGET_DIR}/libpengy_core.a")
    set(PENGY_RUST_STATIC ON)
  elseif(EXISTS "${RUST_TARGET_DIR}/libpengy_core.dylib")
    set(PENGY_CORE_LIB "${RUST_TARGET_DIR}/libpengy_core.dylib")
  endif()
else()
  if(EXISTS "${RUST_TARGET_DIR}/libpengy_core.a")
    set(PENGY_CORE_LIB "${RUST_TARGET_DIR}/libpengy_core.a")
    set(PENGY_RUST_STATIC ON)
  elseif(EXISTS "${RUST_TARGET_DIR}/libpengy_core.so")
    set(PENGY_CORE_LIB "${RUST_TARGET_DIR}/libpengy_core.so")
  endif()
endif()

if(NOT PENGY_CORE_LIB)
  message(FATAL_ERROR "Could not find pengy_core library in ${RUST_TARGET_DIR}. Build Rust first: cd .. && cargo build --release")
endif()

message(STATUS "Pengy core: ${PENGY_CORE_LIB} (static=${PENGY_RUST_STATIC})")

# ── Source files ──────────────────────────────────────────────────

# WIN32 builds a GUI-subsystem exe on Windows (no console window alongside the
# app; Qt6::Core links the WinMain entry point for it). Ignored elsewhere.
add_executable(pengy WIN32
  main.cpp mainwindow.cpp toolconfirmdialog.cpp chathistory.cpp chatview.cpp
  chatinput.cpp chatworker.cpp settingsdialog.cpp tasksdialog.cpp
  editchatdialog.cpp bulkrename.cpp chattitle_ffi.cpp chatsearch_ffi.cpp
  resources.qrc
)

if(WIN32)
  enable_language(RC)
  target_sources(pengy PRIVATE pengy.rc)
endif()

# ── Link ──────────────────────────────────────────────────────────

if(PENGY_RUST_STATIC)
  if(WIN32)
    target_link_libraries(pengy PRIVATE
      Qt6::Core Qt6::Widgets Qt6::Network Qt6::Svg
      ${PENGY_CORE_LIB}
      ws2_32 userenv ntdll bcrypt advapi32
    )
  elseif(APPLE)
    find_package(OpenSSL REQUIRED)
    target_link_libraries(pengy PRIVATE
      Qt6::Core Qt6::Widgets Qt6::Network Qt6::Svg
      ${PENGY_CORE_LIB}
      "${OPENSSL_ROOT_DIR}/lib/libssl.dylib"
      "${OPENSSL_ROOT_DIR}/lib/libcrypto.dylib"
      "-framework Security" "-framework CoreFoundation" "-framework SystemConfiguration"
      pthread dl
    )
  else()
    find_package(OpenSSL REQUIRED)
    target_link_libraries(pengy PRIVATE
      Qt6::Core Qt6::Widgets Qt6::Network Qt6::Svg
      ${PENGY_CORE_LIB}
      OpenSSL::SSL OpenSSL::Crypto
      pthread dl m
    )
  endif()
else()
  target_link_libraries(pengy PRIVATE
    Qt6::Core Qt6::Widgets Qt6::Network Qt6::Svg
    ${PENGY_CORE_LIB}
  )
endif()

target_include_directories(pengy PRIVATE ${CMAKE_BINARY_DIR})

target_include_directories(pengy PRIVATE ${CMAKE_SOURCE_DIR})

# ── RPATH (Linux only, for bundling) ──────────────────────────────
if(NOT APPLE AND NOT WIN32)
  set_target_properties(pengy PROPERTIES
    INSTALL_RPATH "$ORIGIN/../lib"
    BUILD_RPATH "$ORIGIN/../target/release:$ORIGIN/../target/debug"
  )
endif()

# ── Windows: copy Qt DLLs after build ─────────────────────────────
if(WIN32)
  add_custom_command(TARGET pengy POST_BUILD
    COMMAND ${CMAKE_COMMAND} -E echo "Run windeployqt pengy.exe to bundle Qt DLLs"
  )
endif()


# ── Optional GUI unit tests ───────────────────────────────────────
option(PENGY_BUILD_TESTS "Build lightweight Qt GUI tests" OFF)
if(PENGY_BUILD_TESTS)
  enable_testing()
  find_package(Qt6 REQUIRED COMPONENTS Test)

  add_executable(pengy_appicon_test tests/test_appicon.cpp resources.qrc)
  target_include_directories(pengy_appicon_test PRIVATE ${CMAKE_SOURCE_DIR})
  target_link_libraries(pengy_appicon_test PRIVATE Qt6::Core Qt6::Widgets)
  add_test(NAME pengy_appicon_test COMMAND pengy_appicon_test)

  # Starter-skills logic behind Settings → Extras. Needs resources.qrc compiled
  # in, because install() copies the bundled tree out of the Qt resource system.
  add_executable(pengy_skills_test tests/test_skillshelper.cpp resources.qrc)
  target_include_directories(pengy_skills_test PRIVATE ${CMAKE_SOURCE_DIR})
  target_link_libraries(pengy_skills_test PRIVATE Qt6::Core Qt6::Widgets Qt6::Test)
  add_test(NAME pengy_skills_test COMMAND pengy_skills_test)

  # Real Settings dialog, with only unrelated Rust metadata/cache calls stubbed.
  add_executable(pengy_settings_extras_test
    tests/test_settings_extras.cpp settingsdialog.cpp resources.qrc)
  target_compile_definitions(pengy_settings_extras_test PRIVATE PENGY_RUST_EDITION)
  target_include_directories(pengy_settings_extras_test PRIVATE ${CMAKE_SOURCE_DIR})
  target_link_libraries(pengy_settings_extras_test PRIVATE
    Qt6::Core Qt6::Widgets Qt6::Network Qt6::Svg Qt6::Test)
  add_test(NAME pengy_settings_extras_test COMMAND pengy_settings_extras_test)

  add_executable(pengy_compaction_settings_test tests/test_compactionsettings.cpp)
  target_include_directories(pengy_compaction_settings_test PRIVATE ${CMAKE_SOURCE_DIR})
  target_link_libraries(pengy_compaction_settings_test PRIVATE Qt6::Core Qt6::Widgets Qt6::Test)
  add_test(NAME pengy_compaction_settings_test COMMAND pengy_compaction_settings_test)
  add_executable(pengy_chatview_markdown_test
    tests/test_chatview_markdown.cpp chatview.cpp
  )
  target_compile_definitions(pengy_chatview_markdown_test PRIVATE PENGY_UNIT_TEST)
  target_link_libraries(pengy_chatview_markdown_test PRIVATE Qt6::Core Qt6::Widgets Qt6::Network Qt6::Svg)
  target_include_directories(pengy_chatview_markdown_test PRIVATE ${CMAKE_SOURCE_DIR})
  add_test(NAME pengy_chatview_markdown_test COMMAND pengy_chatview_markdown_test)

  add_executable(pengy_chatinput_test tests/test_chatinput_drop.cpp chatinput.cpp)
  target_compile_definitions(pengy_chatinput_test PRIVATE PENGY_UNIT_TEST)
  target_include_directories(pengy_chatinput_test PRIVATE ${CMAKE_SOURCE_DIR})
  target_link_libraries(pengy_chatinput_test PRIVATE Qt6::Core Qt6::Widgets Qt6::Svg)
  add_test(NAME pengy_chatinput_test COMMAND pengy_chatinput_test)

  # The composer's message queue: pure logic, no widgets to instantiate.
  add_executable(pengy_messagequeue_test tests/test_messagequeue.cpp)
  target_include_directories(pengy_messagequeue_test PRIVATE ${CMAKE_SOURCE_DIR})
  target_link_libraries(pengy_messagequeue_test PRIVATE Qt6::Core)
  add_test(NAME pengy_messagequeue_test COMMAND pengy_messagequeue_test)

  # The composer's queue strip and the Enter/Up/Down keys that drive it.
  add_executable(pengy_chatinput_queue_test tests/test_chatinput_queue.cpp chatinput.cpp)
  target_compile_definitions(pengy_chatinput_queue_test PRIVATE PENGY_UNIT_TEST)
  target_include_directories(pengy_chatinput_queue_test PRIVATE ${CMAKE_SOURCE_DIR})
  target_link_libraries(pengy_chatinput_queue_test PRIVATE Qt6::Core Qt6::Widgets Qt6::Svg)
  add_test(NAME pengy_chatinput_queue_test COMMAND pengy_chatinput_queue_test)

  # Tool-confirmation dialog: geometry (it used to open too small to read) and
  # the meaning of each button, including the tab-scoped "don't ask again".
  add_executable(pengy_toolconfirm_test
    tests/test_toolconfirm_dialog.cpp toolconfirmdialog.cpp
  )
  target_compile_definitions(pengy_toolconfirm_test PRIVATE PENGY_UNIT_TEST)
  target_include_directories(pengy_toolconfirm_test PRIVATE ${CMAKE_SOURCE_DIR})
  target_link_libraries(pengy_toolconfirm_test PRIVATE Qt6::Core Qt6::Widgets Qt6::Svg)
  add_test(NAME pengy_toolconfirm_test COMMAND pengy_toolconfirm_test)

  # Edit Chat + Bulk Rename dialogs against a canned ChatTitle (no core, no
  # endpoint). Same test file as PengyCPP's.
  add_executable(pengy_editchat_test
    tests/test_editchat.cpp tests/stub_chattitle.cpp editchatdialog.cpp bulkrename.cpp resources.qrc)
  target_compile_definitions(pengy_editchat_test PRIVATE PENGY_UNIT_TEST)
  target_include_directories(pengy_editchat_test PRIVATE ${CMAKE_SOURCE_DIR})
  target_link_libraries(pengy_editchat_test PRIVATE Qt6::Core Qt6::Widgets Qt6::Svg)
  add_test(NAME pengy_editchat_test COMMAND pengy_editchat_test)

  # chathistory.cpp searches through the Rust core (chatsearch_ffi.cpp), so this test
  # target needs the same platform-specific link set as the main `pengy`
  # target above, not just Qt.
  add_executable(pengy_chathistory_test
    tests/test_chathistory.cpp chathistory.cpp chatsearch_ffi.cpp
  )
  target_compile_definitions(pengy_chathistory_test PRIVATE PENGY_UNIT_TEST)
  if(PENGY_RUST_STATIC)
    if(WIN32)
      target_link_libraries(pengy_chathistory_test PRIVATE
        Qt6::Core Qt6::Widgets Qt6::Network Qt6::Svg
        ${PENGY_CORE_LIB}
        ws2_32 userenv ntdll bcrypt advapi32
      )
    elseif(APPLE)
      target_link_libraries(pengy_chathistory_test PRIVATE
        Qt6::Core Qt6::Widgets Qt6::Network Qt6::Svg
        ${PENGY_CORE_LIB}
        "${OPENSSL_ROOT_DIR}/lib/libssl.dylib"
        "${OPENSSL_ROOT_DIR}/lib/libcrypto.dylib"
        "-framework Security" "-framework CoreFoundation" "-framework SystemConfiguration"
        pthread dl
      )
    else()
      target_link_libraries(pengy_chathistory_test PRIVATE
        Qt6::Core Qt6::Widgets Qt6::Network Qt6::Svg
        ${PENGY_CORE_LIB}
        OpenSSL::SSL OpenSSL::Crypto
        pthread dl m
      )
    endif()
  else()
    target_link_libraries(pengy_chathistory_test PRIVATE
      Qt6::Core Qt6::Widgets Qt6::Network Qt6::Svg
      ${PENGY_CORE_LIB}
    )
  endif()
  target_include_directories(pengy_chathistory_test PRIVATE ${CMAKE_SOURCE_DIR})
  add_test(NAME pengy_chathistory_test COMMAND pengy_chathistory_test)

  # The window's saved geometry. Drives the real MainWindow against the real
  # core in a throw-away PENGY_CONFIG_DIR, so it needs the same platform link
  # set as the main `pengy` target (the constructor calls the Rust config and
  # chat APIs). Built here rather than as a separate object because the window
  # is the unit under test -- the fix is the wiring, not a helper.
  add_executable(pengy_window_geometry_test
    tests/test_mainwindow_geometry.cpp
    mainwindow.cpp toolconfirmdialog.cpp chathistory.cpp chatview.cpp
    chatinput.cpp chatworker.cpp settingsdialog.cpp tasksdialog.cpp
    editchatdialog.cpp bulkrename.cpp chattitle_ffi.cpp chatsearch_ffi.cpp
    resources.qrc
  )
  target_compile_definitions(pengy_window_geometry_test PRIVATE PENGY_UNIT_TEST)
  target_include_directories(pengy_window_geometry_test PRIVATE ${CMAKE_SOURCE_DIR})
  if(PENGY_RUST_STATIC)
    if(WIN32)
      target_link_libraries(pengy_window_geometry_test PRIVATE
        Qt6::Core Qt6::Widgets Qt6::Network Qt6::Svg Qt6::Test
        ${PENGY_CORE_LIB}
        ws2_32 userenv ntdll bcrypt advapi32
      )
    elseif(APPLE)
      target_link_libraries(pengy_window_geometry_test PRIVATE
        Qt6::Core Qt6::Widgets Qt6::Network Qt6::Svg Qt6::Test
        ${PENGY_CORE_LIB}
        "${OPENSSL_ROOT_DIR}/lib/libssl.dylib"
        "${OPENSSL_ROOT_DIR}/lib/libcrypto.dylib"
        "-framework Security" "-framework CoreFoundation" "-framework SystemConfiguration"
        pthread dl
      )
    else()
      target_link_libraries(pengy_window_geometry_test PRIVATE
        Qt6::Core Qt6::Widgets Qt6::Network Qt6::Svg Qt6::Test
        ${PENGY_CORE_LIB}
        OpenSSL::SSL OpenSSL::Crypto
        pthread dl m
      )
    endif()
  else()
    target_link_libraries(pengy_window_geometry_test PRIVATE
      Qt6::Core Qt6::Widgets Qt6::Network Qt6::Svg Qt6::Test
      ${PENGY_CORE_LIB}
    )
  endif()
  add_test(NAME pengy_window_geometry_test COMMAND pengy_window_geometry_test)

  # The question dialog's options wrap. No window, no worker and no Rust core:
  # the option row is the unit under test, so the test builds it directly rather
  # than standing up a MainWindow to reach it.
  add_executable(pengy_question_option_wrap_test tests/test_question_option_wrap.cpp)
  target_compile_definitions(pengy_question_option_wrap_test PRIVATE PENGY_UNIT_TEST)
  target_include_directories(pengy_question_option_wrap_test PRIVATE ${CMAKE_SOURCE_DIR})
  target_link_libraries(pengy_question_option_wrap_test PRIVATE Qt6::Core Qt6::Widgets Qt6::Test)
  add_test(NAME pengy_question_option_wrap_test COMMAND pengy_question_option_wrap_test)
endif()
