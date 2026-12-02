Test '跳过 LightXtreme/Hyper-V 虚拟网卡，选择带默认路由的物理 WLAN IP' {
    $candidates = @(
        [PSCustomObject]@{ Ip = '172.18.0.1'; Name = 'LightXtreme'; Description = 'sing-tun Tunnel'; IsVirtual = $true; IsHardware = $false; HasDefaultRoute = $true; Metric = 0 }
        [PSCustomObject]@{ Ip = '172.20.224.1'; Name = 'vEthernet (Default Switch)'; Description = 'Hyper-V Virtual Ethernet Adapter'; IsVirtual = $true; IsHardware = $false; HasDefaultRoute = $false; Metric = 15 }
        [PSCustomObject]@{ Ip = '192.168.150.15'; Name = 'WLAN'; Description = 'RZ616 Wi-Fi 6E 160MHz'; IsVirtual = $false; IsHardware = $true; HasDefaultRoute = $true; Metric = 50 }
    )
    Assert-Equal '192.168.150.15' (Select-PreferredLanIp $candidates) '应跳过虚拟隧道并选中物理 WLAN'
}

Test '多个物理网卡时优先选择带默认路由的一张' {
    $candidates = @(
        [PSCustomObject]@{ Ip = '192.168.56.1'; Name = 'Ethernet 2'; Description = 'Intel PCIe GbE'; IsVirtual = $false; IsHardware = $true; HasDefaultRoute = $false; Metric = 10 }
        [PSCustomObject]@{ Ip = '192.168.150.15'; Name = 'WLAN'; Description = 'RZ616 Wi-Fi 6E 160MHz'; IsVirtual = $false; IsHardware = $true; HasDefaultRoute = $true; Metric = 50 }
    )
    Assert-Equal '192.168.150.15' (Select-PreferredLanIp $candidates) '应优先带默认路由的物理网卡'
}

Test '只有虚拟或无效地址时返回空，留给兜底逻辑处理' {
    $candidates = @(
        [PSCustomObject]@{ Ip = '172.18.0.1'; Name = 'LightXtreme'; Description = 'sing-tun Tunnel'; IsVirtual = $true; IsHardware = $false; HasDefaultRoute = $true; Metric = 0 }
        [PSCustomObject]@{ Ip = '100.64.0.1'; Name = 'Tailscale'; Description = 'Tailscale Tunnel'; IsVirtual = $true; IsHardware = $false; HasDefaultRoute = $false; Metric = 5 }
        [PSCustomObject]@{ Ip = '127.0.0.1'; Name = 'Loopback'; Description = 'Software Loopback'; IsVirtual = $false; IsHardware = $true; HasDefaultRoute = $true; Metric = 1 }
    )
    Assert-Equal '' ([string](Select-PreferredLanIp $candidates)) '无物理可用地址时应返回 null'
}
