//go:build windows

package main

import (
	"fmt"
	"path/filepath"
	"syscall"
	"unsafe"

	"golang.org/x/sys/windows"
)

func platformElevated() bool {
	return windows.GetCurrentProcessToken().IsElevated()
}

var shell32 = syscall.NewLazyDLL("shell32.dll")
var procShellExecuteW = shell32.NewProc("ShellExecuteW")

func platformLaunchElevated(exe, payloadPath, resultPath string) error {
	verb, err := syscall.UTF16PtrFromString("runas")
	if err != nil {
		return err
	}
	file, err := syscall.UTF16PtrFromString(exe)
	if err != nil {
		return err
	}
	paramsStr := fmt.Sprintf("--elevated-apply \"%s\" \"%s\"", payloadPath, resultPath)
	params, err := syscall.UTF16PtrFromString(paramsStr)
	if err != nil {
		return err
	}
	dir, err := syscall.UTF16PtrFromString(filepath.Dir(exe))
	if err != nil {
		return err
	}
	ret, _, callErr := procShellExecuteW.Call(
		0,
		uintptr(unsafe.Pointer(verb)),
		uintptr(unsafe.Pointer(file)),
		uintptr(unsafe.Pointer(params)),
		uintptr(unsafe.Pointer(dir)),
		1, // SW_SHOWNORMAL
	)
	if ret <= 32 {
		return fmt.Errorf("UAC elevation failed or cancelled: %v", callErr)
	}
	return nil
}
