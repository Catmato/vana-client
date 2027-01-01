# usbkbd.skprx: a kernel plugin that shows a USB keyboard on a PS TV through SceHid. vita/build.sh builds it with
# VitaSDK and puts it in the VPK; the client loads it at start (vita/usbkbd.rs).
cmake_minimum_required(VERSION 3.16)
if(NOT DEFINED CMAKE_TOOLCHAIN_FILE)
  set(CMAKE_TOOLCHAIN_FILE "$ENV{VITASDK}/share/vita.toolchain.cmake" CACHE PATH "toolchain file")
endif()
project(usbkbd C)
include("${VITASDK}/share/vita.cmake" REQUIRED)
add_executable(usbkbd src/main.c src/kbstate.c src/media.c)
target_compile_options(usbkbd PRIVATE -std=gnu17 -Os -Wall -Wextra)
target_link_options(usbkbd PRIVATE -nostdlib)
target_link_libraries(usbkbd SceCpuForDriver_stub SceIofilemgrForDriver_stub SceKernelSuspendForDriver_stub
  SceSysclibForDriver_stub SceSysmemForDriver_stub SceSysrootForKernel_stub ScePowerForDriver_stub
  SceSysconForDriver_stub SceThreadmgrForDriver_stub SceUsbdForDriver_stub taihenForKernel_stub gcc)
vita_create_self(usbkbd.skprx usbkbd CONFIG ${CMAKE_SOURCE_DIR}/exports.yml UNSAFE)
