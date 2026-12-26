%global kver 7.3.3-16.ps5%{?dist}.x86_64
# Modules and vmlinuz as Linux's makefiles leave them.
%global debug_package %{nil}
%global __os_install_post %{nil}
%global _build_id_links none

Name:           kernel-ps5
Version:        7.3.3
Release:        16.ps5%{?dist}
Summary:        Linux for the PS5
License:        GPL-2.0-only AND LicenseRef-AMD-firmware
URL:            https://github.com/psboot-dev/psboot-ps5
Source0:        https://cdn.kernel.org/pub/linux/kernel/v7.x/linux-%{version}.tar.xz#/linux-ps5_7.3.3.orig.tar.xz
Patch0:         ps5.patch
ExclusiveArch:  x86_64
BuildRequires:  bash bc bison cpio diffutils dwarves elfutils-devel elfutils-libelf-devel findutils flex gawk gcc
BuildRequires:  hostname kmod make openssl openssl-devel patch perl-interpreter python3 rsync tar xz zstd
Provides:       kernel-uname-r = %{kver}
Provides:       installonlypkg(kernel)
Requires(post): systemd-udev kmod
AutoReqProv:    no

%description
The kernel and its modules, with ps5-linux-patches.

%package devel
Summary:        Headers of Linux for the PS5
Provides:       kernel-devel-uname-r = %{kver}
Provides:       installonlypkg(kernel)
Requires:       elfutils-libelf-devel gcc make openssl-libs
AutoReqProv:    no

%description devel
To build modules for %{name} %{kver}, by DKMS too.

%prep
echo "79c66dde66cd96877fcde8f7d36aec946b1f423d2b97b5a7b1751b75c764f3d1  %{SOURCE0}" | sha256sum -c
%autosetup -p1 -n linux-%{version}

%build
bash ps5/build.sh compile %{kver}

%install
bash ps5/build.sh image %{buildroot}
bash ps5/build.sh headers %{buildroot} /usr/src/kernels/%{kver}

%post
kernel-install add %{kver} /usr/lib/modules/%{kver}/vmlinuz || exit $?

%preun
kernel-install remove %{kver} || exit $?

%files
%license COPYING ps5/firmware/LICENSE.amdgpu
/usr/lib/modules/%{kver}
%exclude /usr/lib/modules/%{kver}/build
/usr/lib/modprobe.d/moal-%{kver}.conf

%files devel
/usr/src/kernels/%{kver}
/usr/lib/modules/%{kver}/build
