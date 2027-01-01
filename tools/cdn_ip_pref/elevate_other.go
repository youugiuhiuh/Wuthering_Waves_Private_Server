//go:build !linux && !windows

package main

import "errors"

func platformElevated() bool { return false }

func platformLaunchElevated(_, _, _, _ string) error {
	return errors.New("当前平台不支持 hosts 提权写入")
}
