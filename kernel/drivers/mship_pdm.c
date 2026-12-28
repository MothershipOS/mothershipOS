// SPDX-License-Identifier: GPL-2.0
/* mship_pdm: the auxiliary device qcom_pd_mapper binds to. Normally a remoteproc driver makes it; stage 2 has none. */
#include <linux/auxiliary_bus.h>
#include <linux/module.h>
#include <linux/platform_device.h>

static struct platform_device *pdev;
static void rel(struct device *dev) { }
static struct auxiliary_device adev = { .name = "pd-mapper", .dev.release = rel };

static int __init mship_pdm_init(void)
{
	int ret;

	pdev = platform_device_register_simple("mship-pdm", PLATFORM_DEVID_NONE, NULL, 0);
	if (IS_ERR(pdev))
		return PTR_ERR(pdev);
	adev.dev.parent = &pdev->dev;
	ret = auxiliary_device_init(&adev);
	if (!ret) {
		ret = __auxiliary_device_add(&adev, "qcom_common");
		if (ret)
			auxiliary_device_uninit(&adev);
	}
	if (ret)
		platform_device_unregister(pdev);
	return ret;
}
module_init(mship_pdm_init);	/* no exit: stays for as long as the modem runs */
MODULE_DESCRIPTION("pd-mapper device for a modem without a remoteproc");
MODULE_LICENSE("GPL");
